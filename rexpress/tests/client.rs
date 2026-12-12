use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rexpress::{
    HttpServer,
    client::{self, ErrorKind, HttpClient},
};

fn serve(routes: impl FnOnce(&mut HttpServer)) -> String {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = HttpServer::new(&format!("127.0.0.1:{port}"));
    routes(&mut server);
    thread::spawn(move || server.handle_incoming_connections());
    for _ in 0..500 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return format!("http://127.0.0.1:{port}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the server did not start on port {port}");
}

enum Reply {
    Send(String),
    SendAndClose(String),
    Close,
    Hang,
}

fn send(text: &str) -> Reply {
    Reply::Send(text.to_owned())
}

struct Fake {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
}

impl Fake {
    fn start(reply: impl Fn(usize, usize, &str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let reply = Arc::new(reply);

        let (seen, count) = (Arc::clone(&requests), Arc::clone(&connections));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let n = count.fetch_add(1, Ordering::SeqCst);
                let (reply, seen) = (Arc::clone(&reply), Arc::clone(&seen));
                thread::spawn(move || serve_connection(n, stream.unwrap(), &*reply, &seen));
            }
        });
        Self { url, requests, connections }
    }

    fn answering(text: &'static str) -> Self {
        Self::start(move |_, _, _| send(text))
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn serve_connection(
    n: usize,
    mut stream: TcpStream,
    reply: &dyn Fn(usize, usize, &str) -> Reply,
    seen: &Mutex<Vec<String>>,
) {
    let mut buf = Vec::new();
    for index in 0.. {
        let Some(request) = read_request(&mut stream, &mut buf) else { return };
        seen.lock().unwrap().push(request.clone());
        match reply(n, index, &request) {
            Reply::Send(text) => stream.write_all(text.as_bytes()).unwrap(),
            Reply::SendAndClose(text) => return stream.write_all(text.as_bytes()).unwrap(),
            Reply::Close => return,
            Reply::Hang => return thread::sleep(Duration::from_secs(2)),
        }
    }
}

fn read_request(stream: &mut TcpStream, buf: &mut Vec<u8>) -> Option<String> {
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            let len: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse().unwrap());
            let total = end + 4 + len;
            if buf.len() >= total {
                let request = String::from_utf8_lossy(&buf[..total]).into_owned();
                buf.drain(..total);
                return Some(request);
            }
        }
        let mut chunk = [0; 4096];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[test]
fn get_reads_the_status_headers_and_body() {
    let url = serve(|server| {
        server.get("/hello", |req, res| res.text(format!("hello {}", req.query_param("name").unwrap_or_default())));
    });

    let res = client::get(&format!("{url}/hello?name=Ann")).send().unwrap();
    assert_eq!((res.status(), res.text().as_ref()), (200, "hello Ann"));
    assert_eq!(res.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(res.header("Server"), Some("rexpress"));
    assert_eq!(res.url(), format!("{url}/hello?name=Ann"));
}

#[test]
fn an_error_status_is_an_answer_not_an_error() {
    let url = serve(|server| {
        server.get("/fail", |_req, res| res.status(500).json_text(r#"{"error":"down"}"#));
    });
    let api = HttpClient::new();

    let missing = api.get(&format!("{url}/nothing")).send().unwrap();
    assert_eq!(missing.status(), 404);
    let failed = api.get(&format!("{url}/fail")).send().unwrap();
    assert_eq!(failed.status(), 500);
    assert_eq!(failed.json().unwrap().get("error").and_then(|v| v.as_str()), Some("down"));
}

#[cfg(feature = "serde")]
#[test]
fn json_goes_out_and_comes_back_as_structs() {
    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
    struct Todo {
        id: u32,
        title: String,
    }

    let url = serve(|server| {
        server.post("/todos", |req, res| {
            let todo: Todo = req.json()?;
            res.status(201).json(&Todo { id: 7, ..todo });
            Ok(())
        });
    });

    let res = client::post(&format!("{url}/todos")).json(&Todo { id: 0, title: "Buy milk".into() }).send().unwrap();
    assert_eq!(res.status(), 201);
    assert_eq!(res.json_as::<Todo>().unwrap(), Todo { id: 7, title: "Buy milk".into() });

    let error = res.json_as::<Vec<u32>>().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Json);
    assert_eq!(
        error.to_string(),
        format!(
            "POST {url}/todos: the body does not fit the type (invalid type: map, expected a sequence at line 1 \
             column 0); body: {{\"id\":7,\"title\":\"Buy milk\"}}"
        )
    );
}

#[test]
fn forms_and_cookies() {
    let url = serve(|server| {
        server.post("/login", |req, res| {
            let login = req.form().remove("login").unwrap_or_default();
            res.append_header("Set-Cookie", "user=alice; Path=/")
                .append_header("Set-Cookie", "theme=dark; Path=/")
                .text(login);
        });
        server.get("/me", |req, res| res.text(req.header("cookie").unwrap_or("-").to_owned()));
    });

    let login = client::post(&format!("{url}/login")).form([("login", "alice smith")]).send().unwrap();
    assert_eq!(login.text(), "alice smith");
    assert_eq!((login.cookie("user"), login.cookie("theme")), (Some("alice"), Some("dark")));
    assert_eq!(login.headers().filter(|(name, _)| *name == "Set-Cookie").count(), 2);

    let me = client::get(&format!("{url}/me")).cookie("user", "alice").cookie("theme", "dark").send().unwrap();
    assert_eq!(me.text(), "user=alice; theme=dark");
}

#[test]
fn head_has_no_body_and_a_stream_comes_in_chunks() {
    let url = serve(|server| {
        server.get("/page", |_req, res| res.html("<h1>hi</h1>"));
        server.get("/numbers", |_req, res| res.stream((1..=1000).map(|n| format!("{n}\n"))));
    });

    let head = client::head(&format!("{url}/page")).send().unwrap();
    assert_eq!((head.status(), head.body().len(), head.header("content-length")), (200, 0, Some("11")));

    let numbers = client::get(&format!("{url}/numbers")).send().unwrap();
    assert_eq!(numbers.header("transfer-encoding"), Some("chunked"));
    let lines: Vec<&str> = std::str::from_utf8(numbers.body()).unwrap().lines().collect();
    assert_eq!((lines.len(), lines[0], lines[999]), (1000, "1", "1000"));
}

#[test]
fn a_gzipped_body_stays_gzipped() {
    let url = serve(|server| {
        server.get("/long", |_req, res| res.text("rexpress ".repeat(200)));
    });

    let plain = client::get(&format!("{url}/long")).send().unwrap();
    assert_eq!((plain.header("content-encoding"), plain.body().len()), (None, 1800));

    let packed = client::get(&format!("{url}/long")).header("Accept-Encoding", "gzip").send().unwrap();
    assert_eq!(packed.header("content-encoding"), Some("gzip"));
    assert!(packed.body().starts_with(&[0x1f, 0x8b]) && packed.body().len() < 100);
}

#[test]
fn the_server_writes_its_own_length_and_connection_headers() {
    let url = serve(|server| {
        server.get("/managed", |_req, res| {
            res.set_header("Content-Length", "999")
                .set_header("Transfer-Encoding", "chunked")
                .set_header("Server", "custom")
                .set_header("Connection", "close")
                .text("abc");
        });
        server.head("/sized", |_req, res| {
            res.set_header("Content-Length", "1234");
        });
    });

    let res = client::get(&format!("{url}/managed")).send().unwrap();
    let all =
        |name: &str| res.headers().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v).collect::<Vec<_>>();
    assert_eq!(all("content-length"), ["3"]);
    assert_eq!(all("transfer-encoding"), [] as [&str; 0]);
    assert_eq!(all("server"), ["custom"]);
    assert_eq!(all("connection"), ["close"]);
    assert_eq!(res.text(), "abc");

    let head = client::head(&format!("{url}/sized")).send().unwrap();
    assert_eq!((head.header("content-length"), head.body().len()), (Some("1234"), 0));
}

#[test]
fn the_request_on_the_wire() {
    let fake = Fake::answering("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    let api = HttpClient::new();

    api.post(&format!("{}/a?b=1", fake.url)).send().unwrap();
    api.get(&format!("{}/тест#frag", fake.url)).header("X-Id", "7").cookie("a", "1").cookie("b", "2").send().unwrap();
    api.put(&format!("{}/c", fake.url)).header("Host", "example.com").json_text("[1]").send().unwrap();

    let host = fake.url.trim_start_matches("http://");
    assert_eq!(
        fake.requests(),
        [
            format!("POST /a?b=1 HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n\r\n"),
            format!("GET /%D1%82%D0%B5%D1%81%D1%82 HTTP/1.1\r\nHost: {host}\r\nX-Id: 7\r\nCookie: a=1; b=2\r\n\r\n"),
            "PUT /c HTTP/1.1\r\nHost: example.com\r\nContent-Type: application/json\r\nContent-Length: 3\r\n\r\n[1]"
                .to_owned(),
        ]
    );
}

#[test]
fn connections_are_kept_and_used_again() {
    let fake = Fake::answering("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    let api = HttpClient::new();
    for _ in 0..3 {
        assert_eq!(api.get(&fake.url).send().unwrap().text(), "ok");
    }
    let clone = api.clone();
    clone.get(&fake.url).send().unwrap();
    assert_eq!(fake.connections(), 1, "clones share the connections");

    HttpClient::new().get(&fake.url).send().unwrap();
    assert_eq!(fake.connections(), 2, "another client has its own");
}

#[test]
fn a_connection_the_server_ends_is_not_used_again() {
    let closing = Fake::start(|_, _, _| {
        Reply::SendAndClose("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into())
    });
    let old = Fake::start(|_, _, _| send("HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n"));
    let until_close = Fake::start(|_, _, _| Reply::SendAndClose("HTTP/1.1 200 OK\r\n\r\nall of it".into()));
    let api = HttpClient::new();

    for _ in 0..2 {
        api.get(&closing.url).send().unwrap();
        api.get(&old.url).send().unwrap();
        assert_eq!(api.get(&until_close.url).send().unwrap().text(), "all of it");
    }
    assert_eq!((closing.connections(), old.connections(), until_close.connections()), (2, 2, 2));
}

#[test]
fn a_request_goes_again_when_an_idle_connection_was_closed() {
    let reply = |conn: usize, index: usize, _: &str| match (conn, index) {
        (0, 0) => send("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nfirst"),
        (0, _) => Reply::Close,
        _ => send("HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nsecond"),
    };
    let fake = Fake::start(reply);
    let api = HttpClient::new();
    assert_eq!(api.get(&fake.url).send().unwrap().text(), "first");
    assert_eq!(api.get(&fake.url).send().unwrap().text(), "second");
    assert_eq!(fake.connections(), 2);

    let fake = Fake::start(reply);
    let api = HttpClient::new();
    api.get(&fake.url).send().unwrap();
    let error = api.post(&fake.url).body("x").send().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io);
    assert_eq!(error.to_string(), format!("POST {}/: the server closed the connection without an answer", fake.url));
    assert_eq!(fake.requests().len(), 2);
}

#[test]
fn interim_answers_are_skipped() {
    let fake = Fake::answering(
        "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a.css>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
    );
    let res = client::get(&fake.url).send().unwrap();
    assert_eq!((res.status(), res.text().as_ref(), res.header("link")), (200, "ok", None));
}

#[test]
fn redirects_are_answers_unless_followed() {
    let target = Fake::start(|_, _, request| {
        let line = request.lines().next().unwrap().to_owned();
        let auth = request.lines().any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
        let body = format!("{line} auth={auth}");
        send(&format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()))
    });
    let to_target = format!("{}/landed", target.url);
    let redirecting = Fake::start(move |_, _, request| {
        let path = request.split(' ').nth(1).unwrap();
        let location = match path {
            "/see-other" => ("303 See Other", "/after?x=1".to_owned()),
            "/temporary" => ("307 Temporary Redirect", "next".to_owned()),
            "/found" => ("302 Found", "/after".to_owned()),
            "/elsewhere" => ("302 Found", to_target.clone()),
            "/loop" => ("302 Found", "/loop".to_owned()),
            _ => {
                let line = request.lines().next().unwrap().to_owned();
                let body = format!("{line} body={}", request.split("\r\n\r\n").nth(1).unwrap_or(""));
                return send(&format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
            }
        };
        send(&format!("HTTP/1.1 {}\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n", location.0, location.1))
    });
    let url = |path: &str| format!("{}{path}", redirecting.url);

    let passed_on = client::get(&url("/found")).send().unwrap();
    assert_eq!((passed_on.status(), passed_on.header("location")), (302, Some("/after")));

    let api = HttpClient::new().follow_redirects(3);
    let see_other = api.post(&url("/see-other")).body("data").send().unwrap();
    assert_eq!(see_other.text(), "GET /after?x=1 HTTP/1.1 body=");
    assert_eq!(see_other.url(), url("/after?x=1"));
    assert_eq!(api.put(&url("/temporary")).body("data").send().unwrap().text(), "PUT /next HTTP/1.1 body=data");
    assert_eq!(api.post(&url("/found")).body("data").send().unwrap().text(), "GET /after HTTP/1.1 body=");

    let elsewhere = api.get(&url("/elsewhere")).header("Authorization", "Bearer secret").send().unwrap();
    assert_eq!(elsewhere.text(), "GET /landed HTTP/1.1 auth=false");

    let error = api.get(&url("/loop")).send().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TooManyRedirects);
    assert_eq!(error.to_string(), format!("GET {}: more than 3 redirects; the next one goes to /loop", url("/loop")));
}

#[test]
fn errors_name_the_request_and_the_reason() {
    let port = closed_port();
    let refused = client::get(&format!("http://127.0.0.1:{port}/x")).send().unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Connect);
    assert!(
        refused
            .to_string()
            .starts_with(&format!("GET http://127.0.0.1:{port}/x: cannot connect to 127.0.0.1:{port}: ")),
        "{refused}"
    );

    let https = client::get("https://example.com/").send().unwrap_err();
    assert_eq!(https.kind(), ErrorKind::InvalidRequest);
    assert_eq!(
        https.to_string(),
        "GET https://example.com/: https:// is not supported yet: the client speaks http:// only"
    );

    let header = client::get("http://127.0.0.1/").header("X-Bad", "a\r\nInjected: yes").send().unwrap_err();
    assert_eq!(header.to_string(), "GET http://127.0.0.1/: the value of the header X-Bad has a line break");
}

#[test]
fn a_server_that_does_not_answer_gives_a_timeout() {
    let fake = Fake::start(|_, _, _| Reply::Hang);

    let started = Instant::now();
    let quiet = HttpClient::new().read_timeout(Duration::from_millis(100)).get(&fake.url).send().unwrap_err();
    assert!(quiet.is_timeout());
    assert_eq!(quiet.to_string(), format!("GET {}/: the server sent nothing for 100ms", fake.url));

    let whole = HttpClient::new().timeout(Duration::from_millis(150)).get(&fake.url).send().unwrap_err();
    assert!(whole.is_timeout());
    assert_eq!(whole.to_string(), format!("GET {}/: the request took longer than its timeout of 150ms", fake.url));
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
}

#[test]
fn malformed_and_oversized_answers_are_errors() {
    let cases = [
        (
            "garbage\r\n\r\n",
            ErrorKind::InvalidResponse,
            "the answer does not start with an HTTP/1.1 status line: \"garbage\"",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort",
            ErrorKind::InvalidResponse,
            "the answer ends after 5 of the 10 bytes of its body",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n",
            ErrorKind::TooLarge,
            "the body is over the limit of 10 bytes",
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n12345678\r\n8\r\n12345678\r\n0\r\n\r\n",
            ErrorKind::TooLarge,
            "the body is over the limit of 10 bytes",
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            ErrorKind::InvalidResponse,
            "a chunk of the body has a bad size",
        ),
    ];
    for (answer, kind, message) in cases {
        let fake = Fake::start(move |_, _, _| Reply::SendAndClose(answer.to_owned()));
        let error = HttpClient::new().max_body_size(10).get(&fake.url).send().unwrap_err();
        assert_eq!((error.kind(), error.to_string()), (kind, format!("GET {}/: {message}", fake.url)), "{answer:?}");
    }

    let chunked = Fake::answering(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;x=y\r\nWiki\r\n5\r\npedia\r\n0\r\nX-Trailer: 1\r\n\r\n",
    );
    assert_eq!(client::get(&chunked.url).send().unwrap().text(), "Wikipedia");
}
