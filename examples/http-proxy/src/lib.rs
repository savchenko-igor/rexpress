use std::{
    mem,
    sync::Arc,
    time::{Duration, Instant},
};

use rexpress::{HttpServer, Request, Response, client::HttpClient};

const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

const SET_BY_CLIENT: [&str; 3] = ["host", "content-length", "expect"];

const SET_BY_SERVER: [&str; 2] = ["date", "server"];

const PRINTED_BODY: usize = 2000;

struct Proxy {
    upstream: String,
    client: HttpClient,
    verbose: bool,
}

pub fn app(upstream: &str, timeout: Duration, verbose: bool) -> HttpServer {
    let proxy = Arc::new(Proxy {
        upstream: upstream.trim_end_matches('/').to_owned(),
        client: HttpClient::new().timeout(timeout),
        verbose,
    });

    let mut server = HttpServer::new("127.0.0.1:7882");
    let root = Arc::clone(&proxy);
    server.all("/", move |req, res| root.forward(req, res));
    server.all("/*path", move |req, res| proxy.forward(req, res));
    server
}

impl Proxy {
    fn forward(&self, req: &mut Request, res: &mut Response) {
        let started = Instant::now();
        let url = format!("{}{}", self.upstream, req.original_url());

        let named = connection_tokens(req.header("connection"));
        let mut headers: Vec<(String, String)> = req
            .headers()
            .filter(|(name, _)| passes(name, &named) && !is_one_of(name, &SET_BY_CLIENT))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        if let Some(host) = req.header("host") {
            headers.push(("X-Forwarded-Host".to_owned(), host.to_owned()));
        }
        headers.push(("X-Forwarded-Proto".to_owned(), "http".to_owned()));

        let mut upstream = self.client.request(&req.method, &url);
        for (name, value) in &headers {
            upstream = upstream.header(name, value);
        }
        let body = mem::take(&mut req.body);
        let sent = body.len();
        if !body.is_empty() {
            upstream = upstream.body(body);
        }

        let sent_size = if sent > 0 { format!(", {sent} B") } else { String::new() };
        let line = format!("[w{}] {} {}{sent_size} ->", req.worker(), req.method, req.original_url());
        let elapsed = || format!("{:.2} ms", started.elapsed().as_secs_f64() * 1000.0);

        match upstream.send() {
            Ok(answer) => {
                res.status(answer.status());
                let named = connection_tokens(answer.header("connection"));
                for (name, value) in answer.headers() {
                    if passes(name, &named) && !is_one_of(name, &SET_BY_SERVER) {
                        res.append_header(name, value);
                    }
                }

                let content_type = answer.header("content-type").unwrap_or("no type").to_owned();
                let received = answer.body().len();
                eprintln!("{line} {} {content_type}, {received} B in {}", answer.status(), elapsed());
                if self.verbose {
                    eprintln!("  > {} {url}", req.method);
                    print_headers("  >", headers.iter().map(|(name, value)| (name.as_str(), value.as_str())));
                    eprintln!("  < {}", answer.status());
                    print_headers("  <", answer.headers());
                    print_body(&content_type, answer.body());
                }

                let body = answer.into_body();
                if !body.is_empty() {
                    res.send(body);
                }
            }
            Err(error) => {
                let status = if error.is_timeout() { 504 } else { 502 };
                eprintln!("{line} {status} in {}: {error}", elapsed());
                res.status(status).text(if status == 504 { "Gateway Timeout" } else { "Bad Gateway" });
            }
        }
    }
}

fn connection_tokens(value: Option<&str>) -> Vec<String> {
    value.unwrap_or_default().split(',').map(|name| name.trim().to_ascii_lowercase()).collect()
}

fn passes(name: &str, named: &[String]) -> bool {
    !is_one_of(name, &HOP_BY_HOP) && !named.iter().any(|n| name.eq_ignore_ascii_case(n))
}

fn is_one_of(name: &str, names: &[&str]) -> bool {
    names.iter().any(|n| name.eq_ignore_ascii_case(n))
}

fn print_headers<'a>(prefix: &str, headers: impl Iterator<Item = (&'a str, &'a str)>) {
    for (name, value) in headers {
        eprintln!("{prefix} {name}: {value}");
    }
}

fn print_body(content_type: &str, body: &[u8]) {
    let text =
        content_type.starts_with("text/") || ["json", "xml", "javascript"].iter().any(|t| content_type.contains(t));
    match std::str::from_utf8(body) {
        _ if body.is_empty() => {}
        Ok(body) if text && body.len() <= PRINTED_BODY => eprintln!("{body}"),
        Ok(body) if text => eprintln!("{}... ({} B)", body.chars().take(PRINTED_BODY).collect::<String>(), body.len()),
        _ => eprintln!("({} B of {content_type})", body.len()),
    }
}
