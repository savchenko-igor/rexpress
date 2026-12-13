use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use rexpress::{HttpServer, Request, Response, Router, testing::TestClient};

fn serve(routes: impl FnOnce(&mut HttpServer)) -> u16 {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = HttpServer::new(&format!("127.0.0.1:{port}"));
    routes(&mut server);
    thread::spawn(move || server.handle_incoming_connections());
    for _ in 0..500 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return port;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the server did not start on port {port}");
}

struct Client {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Client {
    fn connect(port: u16) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Self { stream, buf: Vec::new() }
    }

    fn send(&mut self, bytes: impl AsRef<[u8]>) {
        self.stream.write_all(bytes.as_ref()).unwrap();
    }

    fn fill(&mut self) -> bool {
        let mut piece = [0; 64 * 1024];
        let n = self.stream.read(&mut piece).unwrap();
        self.buf.extend_from_slice(&piece[..n]);
        n > 0
    }

    fn until(&mut self, end: &[u8]) -> Vec<u8> {
        loop {
            if let Some(at) = self.buf.windows(end.len()).position(|window| window == end) {
                return self.buf.drain(..at + end.len()).take(at).collect();
            }
            assert!(self.fill(), "the connection closed early: {:?}", String::from_utf8_lossy(&self.buf));
        }
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        while self.buf.len() < n {
            assert!(self.fill(), "the connection closed early");
        }
        self.buf.drain(..n).collect()
    }

    fn head(&mut self) -> String {
        String::from_utf8(self.until(b"\r\n\r\n")).unwrap()
    }

    fn chunk(&mut self) -> Vec<u8> {
        let line = String::from_utf8(self.until(b"\r\n")).unwrap();
        let data = self.take(usize::from_str_radix(line.trim(), 16).unwrap());
        assert_eq!(self.take(2), b"\r\n");
        data
    }

    fn response(&mut self) -> (String, Vec<u8>) {
        let head = self.head();
        let lower = head.to_ascii_lowercase();
        let body = if lower.contains("transfer-encoding: chunked") {
            let mut body = Vec::new();
            loop {
                let chunk = self.chunk();
                if chunk.is_empty() {
                    break body;
                }
                body.extend(chunk);
            }
        } else {
            let length = lower.lines().find_map(|line| line.strip_prefix("content-length: "));
            self.take(length.map_or(0, |length| length.trim().parse().unwrap()))
        };
        (head, body)
    }

    fn closed(&mut self) -> bool {
        self.buf.is_empty() && !self.fill()
    }
}

fn put(path: &str, body: &str) -> String {
    format!("PUT {path} HTTP/1.1\r\nHost: h\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

fn count(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let mut body = req.body_reader();
    let (mut total, mut sum, mut piece) = (0u64, 0u64, [0; 8 * 1024]);
    loop {
        let n = body.read(&mut piece)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        sum = piece[..n].iter().fold(sum, |sum, &byte| sum.wrapping_mul(31).wrapping_add(u64::from(byte)));
    }
    res.text(format!("{total} {sum}"));
    Ok(())
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |sum: u64, &byte| sum.wrapping_mul(31).wrapping_add(u64::from(byte)))
}

#[test]
fn a_body_far_over_the_limit_streams_to_the_handler_and_the_connection_stays() {
    let port = serve(|server| {
        server.handle_requests("/upload", |req, res, _next| count(req, res));
        server.get("/ping", |_req, res| res.text("pong"));
    });
    let body = pattern(48 * 1024 * 1024);
    let mut client = Client::connect(port);
    client.send(format!("PUT /upload HTTP/1.1\r\nHost: h\r\nContent-Length: {}\r\n\r\n", body.len()));
    for piece in body.chunks(1024 * 1024) {
        client.send(piece);
    }
    let (head, answer) = client.response();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(String::from_utf8(answer).unwrap(), format!("{} {}", body.len(), checksum(&body)));

    client.send("PUT /upload HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n");
    for piece in body[..3 * 1024 * 1024 + 17].chunks(700 * 1024) {
        client.send(format!("{:x};ext=1\r\n", piece.len()));
        client.send(piece);
        client.send("\r\n");
    }
    client.send("0\r\nX-Trailer: t\r\n\r\n");
    let expected = &body[..3 * 1024 * 1024 + 17];
    assert_eq!(client.response().1, format!("{} {}", expected.len(), checksum(expected)).into_bytes());

    client.send("GET /ping HTTP/1.1\r\nHost: h\r\n\r\n");
    assert_eq!(client.response().1, b"pong");
}

#[test]
fn an_answer_goes_out_while_the_handler_is_still_writing() {
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let port = serve(move |server| {
        server.handle_requests("/live", move |_req, res, _next| {
            res.set_header("X-Live", "yes");
            let mut out = res.body_writer();
            out.write_all(b"first")?;
            wait.lock().unwrap().recv()?;
            out.write_all(b"second")?;
            Ok(())
        });
    });
    let mut client = Client::connect(port);
    client.send("GET /live HTTP/1.1\r\nHost: h\r\n\r\n");
    let head = client.head().to_ascii_lowercase();
    assert!(head.contains("transfer-encoding: chunked") && head.contains("x-live: yes"), "{head}");
    assert!(head.contains("content-type: application/octet-stream") && head.contains("keep-alive"), "{head}");
    assert_eq!(client.chunk(), b"first");
    go.send(()).unwrap();
    assert_eq!((client.chunk(), client.chunk()), (b"second".to_vec(), Vec::new()));

    client.send("HEAD /live HTTP/1.1\r\nHost: h\r\n\r\n");
    go.send(()).unwrap();
    assert!(client.head().starts_with("HTTP/1.1 200"));
    client.send("GET /live HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n");
    go.send(()).unwrap();
    let (head, body) = client.response();
    assert!(head.contains("Connection: close") && body == b"firstsecond", "{head}");
    assert!(client.closed());
}

#[test]
fn an_answer_with_a_content_length_goes_out_whole_or_closes() {
    let port = serve(|server| {
        server.handle_requests("/sized", |req, res, _next| {
            res.set_header("Content-Length", "6");
            let mut out = res.body_writer();
            out.write_all(b"abc")?;
            if req.query_param("short").is_none() {
                out.write_all(b"def")?;
            }
            Ok(())
        });
    });
    let mut client = Client::connect(port);
    client.send("GET /sized HTTP/1.1\r\nHost: h\r\n\r\n");
    let (head, body) = client.response();
    assert!(head.contains("Content-Length: 6") && !head.contains("chunked") && body == b"abcdef", "{head}");
    client.send("GET /sized?short HTTP/1.1\r\nHost: h\r\n\r\n");
    assert!(client.head().contains("Content-Length: 6"));
    assert_eq!(client.take(3), b"abc");
    assert!(client.closed(), "three bytes are missing, so the connection closes");
}

#[test]
fn a_handler_passes_with_next_and_the_routes_get_the_whole_body() {
    let port = serve(|server| {
        server.use_middleware("/files", |req, res, next| {
            if req.header("authorization").is_none() {
                return res.status(401).text("who are you");
            }
            next.run(req, res);
        });
        server.handle_requests("/files", |req, res, next| {
            if req.method != "PUT" {
                next.run(req, res);
                return Ok(());
            }
            let streamed = io::copy(&mut req.body_reader(), &mut io::sink())?;
            res.text(format!("streamed {streamed}"));
            Ok(())
        });
        server.post("/files/note", |req, res| res.text(format!("posted {}", req.body_str())));
    });
    let mut client = Client::connect(port);
    client.send("PUT /files/a HTTP/1.1\r\nHost: h\r\nAuthorization: x\r\nContent-Length: 5\r\n\r\nhello");
    assert_eq!(client.response().1, b"streamed 5");
    client.send("POST /files/note HTTP/1.1\r\nHost: h\r\nAuthorization: x\r\nContent-Length: 3\r\n\r\nabc");
    assert_eq!(client.response().1, b"posted abc");
    let big = 2 * 1024 * 1024;
    client.send(format!("POST /files/note HTTP/1.1\r\nHost: h\r\nAuthorization: x\r\nContent-Length: {big}\r\n\r\n"));
    let (head, _) = client.response();
    assert!(head.starts_with("HTTP/1.1 413") && head.contains("Connection: close"), "{head}");

    let mut client = Client::connect(port);
    client.send("PUT /files/a HTTP/1.1\r\nHost: h\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n");
    let (head, body) = client.response();
    assert!(head.starts_with("HTTP/1.1 401") && body == b"who are you", "{head}");
    assert!(client.closed());
}

#[test]
fn continue_goes_out_when_the_handler_starts_to_read() {
    let port = serve(|server| server.handle_requests("/upload", |req, res, _next| count(req, res)));
    let mut client = Client::connect(port);
    client.send("PUT /upload HTTP/1.1\r\nHost: h\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n");
    assert_eq!(client.head(), "HTTP/1.1 100 Continue");
    client.send("hello");
    assert_eq!(client.response().1, format!("5 {}", checksum(b"hello")).into_bytes());
}

#[test]
fn pipelined_requests_after_a_streamed_one_are_answered_in_order() {
    let port = serve(|server| {
        server.handle_requests("/upload", |req, res, _next| count(req, res));
        server.get("/ping", |_req, res| res.text("pong"));
    });
    let mut client = Client::connect(port);
    let mut batch = put("/upload", "abc");
    batch += "GET /ping HTTP/1.1\r\nHost: h\r\n\r\n";
    batch += &put("/upload", "de");
    client.send(batch);
    assert_eq!(client.response().1, format!("3 {}", checksum(b"abc")).into_bytes());
    assert_eq!(client.response().1, b"pong");
    assert_eq!(client.response().1, format!("2 {}", checksum(b"de")).into_bytes());
}

#[test]
fn a_pause_longer_than_the_idle_timeout_ends_the_request() {
    let port = serve(|server| {
        server.handle_requests("/upload", |req, res, _next| {
            let mut body = req.body_reader();
            body.set_idle_timeout(Duration::from_millis(200));
            let read = io::copy(&mut body, &mut io::sink());
            let timed_out = read.is_err_and(|e| e.kind() == io::ErrorKind::TimedOut);
            res.status(408).text(format!("timed out: {timed_out}"));
        });
    });
    let mut client = Client::connect(port);
    let started = Instant::now();
    client.send("PUT /upload HTTP/1.1\r\nHost: h\r\nContent-Length: 10\r\n\r\nhalf.");
    let (head, body) = client.response();
    assert!(head.starts_with("HTTP/1.1 408") && head.contains("Connection: close"), "{head}");
    assert_eq!(body, b"timed out: true");
    assert!(client.closed());
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[test]
fn a_handler_reads_and_writes_at_once() {
    let port = serve(|server| {
        server.handle_requests("/echo", |req, res, _next| {
            let (mut body, mut out) = (req.body_reader(), res.body_writer());
            let mut piece = [0; 4096];
            loop {
                let n = body.read(&mut piece)?;
                if n == 0 {
                    return Ok(());
                }
                out.write_all(&piece[..n].to_ascii_uppercase())?;
            }
        });
    });
    let mut client = Client::connect(port);
    client.send("POST /echo HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n");
    client.send("5\r\nfirst\r\n");
    let head = client.head();
    assert!(head.starts_with("HTTP/1.1 200") && head.contains("Connection: close"), "{head}");
    assert_eq!(client.chunk(), b"FIRST");
    client.send("6\r\nsecond\r\n");
    assert_eq!(client.chunk(), b"SECOND");
    client.send("0\r\n\r\n");
    assert!(client.chunk().is_empty());
    assert!(client.closed());
}

#[test]
fn an_error_in_the_middle_of_an_answer_cuts_it_off() {
    let port = serve(|server| {
        server.handle_requests("/broken", |_req, res, _next| {
            res.body_writer().write_all(b"part")?;
            Err(io::Error::other("the source broke").into())
        });
    });
    let mut client = Client::connect(port);
    client.send("GET /broken HTTP/1.1\r\nHost: h\r\n\r\n");
    assert!(client.head().starts_with("HTTP/1.1 200"));
    assert_eq!(client.chunk(), b"part");
    assert!(client.closed(), "the answer must end without its last chunk");
}

#[test]
fn the_test_client_runs_stream_handlers_in_memory() {
    let mut files = Router::new();
    files.handle_requests("/", |req, res, next| {
        if req.method == "POST" {
            next.run(req, res);
            return Ok(());
        }
        let mut text = String::new();
        req.body_reader().read_to_string(&mut text)?;
        res.status(201).body_writer().write_all(text.to_uppercase().as_bytes())?;
        Ok(())
    });
    files.post("/note", |req, res| res.text(format!("{} bytes", req.body.len())));
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_max_body_size(4);
    server.mount("/files", files);
    let client = TestClient::new(server);

    let answer = client.put("/files/a").body("over the limit").send();
    assert_eq!((answer.status(), answer.text().as_ref()), (201, "OVER THE LIMIT"));
    assert_eq!(answer.header("content-type"), Some("application/octet-stream"));
    assert_eq!(client.post("/files/note").body("four").send().text(), "4 bytes");
    client.post("/files/note").body("five!").send().expect_status(413);
}
