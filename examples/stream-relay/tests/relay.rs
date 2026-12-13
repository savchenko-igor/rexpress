use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};

use rexpress::testing::TestClient;
use stream_relay::{app, meter};

fn capitals() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let (mut stream, mut piece) = (&stream, [0; 4096]);
                while let Ok(n @ 1..) = stream.read(&mut piece) {
                    stream.write_all(&piece[..n].to_ascii_uppercase()).unwrap();
                }
            });
        }
    });
    addr
}

fn closed_port() -> String {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string()
}

#[test]
fn a_body_goes_to_the_service_and_its_answer_comes_back() {
    let client = TestClient::new(app("127.0.0.1:0", &capitals()));
    let answer = client.put("/relay").body("hello, relay").send();
    assert_eq!((answer.status(), answer.text().as_ref()), (200, "HELLO, RELAY"));
    assert_eq!(client.post("/relay").body("abc").send().text(), "ABC");
}

#[test]
fn the_meter_counts_what_came_through() {
    let client = TestClient::new(app("127.0.0.1:0", &meter("127.0.0.1:0").unwrap()));
    let text = client.put("/relay").body(vec![7; 100_000]).send().text().into_owned();
    assert!(text.starts_with("done: 100000 bytes in "), "{text}");
}

#[test]
fn other_methods_go_on_to_the_routes_and_a_missing_service_is_502() {
    let target = closed_port();
    let client = TestClient::new(app("127.0.0.1:0", &target));
    let about = client.get("/relay").send();
    assert_eq!(about.text(), format!("PUT or POST a body here: it goes on to {target}, and its answer comes back\n"));
    client.put("/relay").body("x").send().expect_status(502);
    client.delete("/relay").send().expect_status(405);
}

fn start(port: &str) -> TcpStream {
    let server = app(&format!("127.0.0.1:{port}"), &meter("127.0.0.1:0").unwrap());
    thread::spawn(move || server.handle_incoming_connections());
    for _ in 0..500 {
        if let Ok(stream) = TcpStream::connect(format!("127.0.0.1:{port}")) {
            return stream;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the relay did not start on port {port}");
}

fn unchunk(mut body: &str) -> String {
    let mut text = String::new();
    loop {
        let (size, rest) = body.split_once("\r\n").unwrap();
        let size = usize::from_str_radix(size, 16).unwrap();
        if size == 0 {
            return text;
        }
        text.push_str(&rest[..size]);
        body = &rest[size + 2..];
    }
}

#[test]
fn a_body_far_over_the_body_limit_passes_through_a_real_port() {
    let mut stream = start(closed_port().rsplit_once(':').unwrap().1);
    let size = 64 * 1024 * 1024;
    let head = format!("PUT /relay HTTP/1.1\r\nHost: h\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    let piece = vec![1; 1024 * 1024];
    for _ in 0..size / piece.len() {
        stream.write_all(&piece).unwrap();
    }
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200") && head.contains("Transfer-Encoding: chunked"), "{head}");
    let text = unchunk(body);
    assert!(text.lines().last().unwrap().starts_with(&format!("done: {size} bytes in ")), "{text}");
}
