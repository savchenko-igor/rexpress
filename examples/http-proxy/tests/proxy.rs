use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use http_proxy::app;
use rexpress::testing::TestClient;

struct Upstream {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Upstream {
    fn start(reply: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (seen, reply) = (Arc::clone(&requests), Arc::new(reply));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (seen, reply) = (Arc::clone(&seen), Arc::clone(&reply));
                thread::spawn(move || serve(stream.unwrap(), &seen, &*reply));
            }
        });
        Self { url, requests }
    }

    fn answering(answer: &'static str) -> Self {
        Self::start(move |_| Some(answer.to_owned()))
    }

    fn last_request(&self) -> String {
        self.requests.lock().unwrap().last().cloned().expect("no request reached the upstream")
    }
}

fn serve(mut stream: TcpStream, seen: &Mutex<Vec<String>>, reply: &dyn Fn(&str) -> Option<String>) {
    let mut buf = Vec::new();
    loop {
        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            let mut chunk = [0; 4096];
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
        let len: usize =
            head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |v| v.trim().parse().unwrap());
        if buf.len() < end + 4 + len {
            let mut chunk = [0; 4096];
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            continue;
        }
        let request: String = String::from_utf8_lossy(&buf[..end + 4 + len]).into_owned();
        buf.drain(..end + 4 + len);
        seen.lock().unwrap().push(request.clone());
        match reply(&request) {
            Some(answer) => stream.write_all(answer.as_bytes()).unwrap(),
            None => return thread::sleep(Duration::from_secs(2)),
        }
    }
}

fn proxy(upstream: &Upstream) -> TestClient {
    TestClient::new(app(&upstream.url, Duration::from_secs(5), false))
}

#[test]
fn a_request_goes_on_with_its_path_query_headers_and_body() {
    let upstream = Upstream::answering("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    let client = proxy(&upstream);

    client
        .post("/api/a%20b/?x=1&y=%2F")
        .header("Host", "gate.example")
        .header("X-Trace", "7")
        .header("Connection", "keep-alive, X-Hop")
        .header("X-Hop", "only for the proxy")
        .header("Keep-Alive", "timeout=5")
        .body("alice")
        .send()
        .expect_status(200);

    let host = upstream.url.trim_start_matches("http://");
    assert_eq!(
        upstream.last_request(),
        format!(
            "POST /api/a%20b/?x=1&y=%2F HTTP/1.1\r\nHost: {host}\r\nx-trace: 7\r\nX-Forwarded-Host: gate.example\r\n\
             X-Forwarded-Proto: http\r\nContent-Length: 5\r\n\r\nalice"
        )
    );
}

#[test]
fn the_answer_comes_back_with_its_status_headers_and_body() {
    let upstream = Upstream::answering(
        "HTTP/1.1 201 Created\r\nDate: Mon, 01 Jan 2024 00:00:00 GMT\r\nServer: upstream\r\n\
         Content-Type: application/json\r\nTransfer-Encoding: chunked\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\n\
         Location: /items/1\r\nConnection: keep-alive, X-Hop\r\nX-Hop: no\r\n\r\n\
         8\r\n{\"id\":1}\r\n0\r\n\r\n",
    );
    let res = proxy(&upstream).get("/items").send();

    res.expect_status(201);
    let headers: Vec<(&str, &str)> = res.headers().collect();
    assert_eq!(
        headers,
        [("Content-Type", "application/json"), ("Set-Cookie", "a=1"), ("Set-Cookie", "b=2"), ("Location", "/items/1"),]
    );
    assert_eq!(res.text(), r#"{"id":1}"#);
}

#[test]
fn the_root_path_head_and_errors_of_the_upstream_go_through() {
    let upstream = Upstream::start(|request| {
        let line = request.lines().next().unwrap().to_owned();
        Some(match line.as_str() {
            "HEAD / HTTP/1.1" => {
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 1234\r\n\r\n".to_owned()
            }
            "GET / HTTP/1.1" => "HTTP/1.1 302 Found\r\nLocation: /login\r\nContent-Length: 0\r\n\r\n".to_owned(),
            _ => "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n\r\nnot found".to_owned(),
        })
    });
    let client = proxy(&upstream);

    let head = client.head("/").send();
    head.expect_status(200).expect_header("content-type", "text/html");
    assert!(head.body().is_empty());

    client.get("/").send().expect_status(302).expect_header("location", "/login");

    let missing = client.delete("/nothing").send();
    missing.expect_status(404);
    assert_eq!(missing.text(), "not found");
}

#[test]
fn an_unreachable_upstream_gives_502_and_a_silent_one_504() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let unreachable = TestClient::new(app(&format!("http://127.0.0.1:{port}"), Duration::from_secs(5), false));
    let res = unreachable.get("/api/status").send();
    res.expect_status(502);
    assert_eq!(res.text(), "Bad Gateway");

    let silent = Upstream::start(|_| None);
    let slow = TestClient::new(app(&silent.url, Duration::from_millis(100), false));
    let res = slow.get("/api/status").send();
    res.expect_status(504);
    assert_eq!(res.text(), "Gateway Timeout");
}
