use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};

use rexpress::{HttpServer, Request, Response, Router, client, testing::TestClient};

const MIB: usize = 1024 * 1024;

fn size(req: &mut Request, res: &mut Response) {
    res.text(req.body.len().to_string());
}

fn describe(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let form = req.multipart()?;
    let mut lines: Vec<String> = form.fields.iter().map(|(name, value)| format!("{name}={value}")).collect();
    for file in &form.files {
        lines.push(format!("{}={} {} {}", file.field, file.file_name, file.content_type, file.bytes.len()));
    }
    res.text(lines.join("\n"));
    Ok(())
}

fn chunked(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in body.chunks(64 * 1024) {
        out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

#[test]
fn fields_and_files_reach_the_handler() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.post("/upload", describe);
    let client = TestClient::new(server);

    let res = client
        .post("/upload")
        .field("title", "Holiday \"2026\"")
        .attach("photos", "cat.png", [0x89, b'P', b'N', b'G'])
        .attach("photos", "notes.txt", "hello")
        .field("tags", "sea")
        .send();
    res.expect_status(200);
    assert_eq!(
        res.text(),
        "title=Holiday \"2026\"\ntags=sea\nphotos=cat.png image/png 4\nphotos=notes.txt text/plain; charset=utf-8 5"
    );
}

#[test]
fn a_body_that_is_not_multipart_is_415_and_a_malformed_one_400() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.post("/upload", describe);
    let client = TestClient::new(server);

    let form = client.post("/upload").form([("title", "x")]).send();
    form.expect_status(415);
    assert_eq!(form.text(), r#"{"error":"expected a multipart body with Content-Type: multipart/form-data"}"#);

    let no_boundary = client.post("/upload").header("Content-Type", "multipart/form-data").body("--x--").send();
    no_boundary.expect_status(400);
    assert_eq!(no_boundary.text(), r#"{"error":"invalid multipart body: Content-Type has no boundary"}"#);

    let cut = client
        .post("/upload")
        .header("Content-Type", "multipart/form-data; boundary=b")
        .body("--b\r\nContent-Disposition: form-data; name=a\r\n\r\nno end")
        .send();
    cut.expect_status(400);
    assert_eq!(cut.text(), r#"{"error":"invalid multipart body: the body ends before the last boundary"}"#);
}

#[test]
fn a_route_takes_a_larger_or_a_smaller_body_than_the_server() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.post("/notes", size);
    server.route("/photos").get(size).max_body_size(3 * MIB).post(size).put(size);
    server.route("/login").max_body_size(16).post(size);
    let client = TestClient::new(server);

    let big = vec![b'x'; 2 * MIB];
    assert_eq!(client.post("/photos").body(big.clone()).send().text(), (2 * MIB).to_string());
    client.put("/photos").body(big.clone()).send().expect_status(200);
    let res = client.post("/photos").header("Transfer-Encoding", "chunked").body(chunked(&big)).send();
    assert_eq!(res.text(), (2 * MIB).to_string());

    client.post("/photos").body(vec![b'x'; 3 * MIB + 1]).send().expect_status(413);
    client.get("/photos").body(big.clone()).send().expect_status(413);
    client.post("/notes").body(big.clone()).send().expect_status(413);
    client.post("/notes").header("Transfer-Encoding", "chunked").body(chunked(&big)).send().expect_status(413);
    client.post("/login").body("x".repeat(17)).send().expect_status(413);
    client.post("/login").body("x".repeat(16)).send().expect_status(200);
}

#[test]
fn set_max_body_size_changes_the_limit_of_the_other_routes() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_max_body_size(100);
    server.post("/notes", size);
    server.route("/photos").max_body_size(1000).post(size);
    let client = TestClient::new(server);

    client.post("/notes").body("x".repeat(100)).send().expect_status(200);
    client.post("/notes").body("x".repeat(101)).send().expect_status(413);
    client.post("/photos").body("x".repeat(1000)).send().expect_status(200);
    client.post("/missing").body("x".repeat(101)).send().expect_status(413);
    client.post("/missing").body("x".repeat(100)).send().expect_status(404);
}

#[test]
fn a_mounted_router_keeps_the_limits_of_its_routes() {
    let mut photos = Router::new();
    photos.route("/").max_body_size(3 * MIB).post(size);
    photos.route("/:id").max_body_size(10).put(size);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.mount("/photos", photos);
    let client = TestClient::new(server);

    client.post("/photos").body(vec![b'x'; 2 * MIB]).send().expect_status(200);
    client.put("/photos/7").body("x".repeat(10)).send().expect_status(200);
    client.put("/photos/7").body("x".repeat(11)).send().expect_status(413);
}

fn serve(routes: impl FnOnce(&mut HttpServer)) -> String {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = HttpServer::new(&format!("127.0.0.1:{port}"));
    routes(&mut server);
    thread::spawn(move || server.handle_incoming_connections());
    for _ in 0..500 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return format!("127.0.0.1:{port}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the server did not start on port {port}");
}

fn photos_and_notes(server: &mut HttpServer) {
    server.route("/photos").max_body_size(8 * MIB).post(size);
    server.post("/notes", size);
}

fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

#[test]
fn an_upload_over_the_default_read_buffer_is_read_whole_on_a_real_port() {
    let addr = serve(photos_and_notes);
    let body = vec![b'x'; 5 * MIB];

    let res = client::post(&format!("http://{addr}/photos")).body(body.clone()).send().unwrap();
    assert_eq!((res.status(), res.text().into_owned()), (200, (5 * MIB).to_string()));

    let mut stream = TcpStream::connect(&addr).unwrap();
    let head = "POST /photos HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    stream.write_all(&[head.as_bytes(), &chunked(&body)].concat()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.ends_with("\r\n\r\n5242880"), "{answer}");

    let res = client::post(&format!("http://{addr}/notes")).body(body).send().unwrap();
    assert_eq!(res.status(), 413);
}

#[test]
fn expect_continue_gets_100_where_the_body_fits_and_413_where_it_does_not() {
    let addr = serve(photos_and_notes);
    let request = |path: &str| {
        format!("POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n", 5 * MIB)
    };

    let mut stream = TcpStream::connect(&addr).unwrap();
    stream.write_all(request("/photos").as_bytes()).unwrap();
    assert_eq!(read_head(&mut stream), "HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(&vec![b'x'; 5 * MIB]).unwrap();
    assert!(read_head(&mut stream).starts_with("HTTP/1.1 200 OK\r\n"));

    let mut stream = TcpStream::connect(&addr).unwrap();
    stream.write_all(request("/notes").as_bytes()).unwrap();
    assert!(read_head(&mut stream).starts_with("HTTP/1.1 413 Payload Too Large\r\n"));
}

#[test]
fn pipelined_bodies_over_the_read_buffer_wait_while_a_handler_thread_works() {
    let addr = serve(|server| {
        server.set_handler_threads(2);
        server.post("/slow", |req, res| {
            thread::sleep(Duration::from_millis(200));
            res.text(req.body.len().to_string());
        });
    });
    let mut stream = TcpStream::connect(&addr).unwrap();
    let mut writer = stream.try_clone().unwrap();
    let sender = thread::spawn(move || {
        for close in [false, false, true] {
            let connection = if close { "Connection: close\r\n" } else { "" };
            let head = format!("POST /slow HTTP/1.1\r\nHost: x\r\nContent-Length: {MIB}\r\n{connection}\r\n");
            writer.write_all(&[head.as_bytes(), &vec![b'x'; MIB]].concat()).unwrap();
        }
    });
    let mut answers = String::new();
    stream.read_to_string(&mut answers).unwrap();
    sender.join().unwrap();
    assert_eq!(answers.matches("HTTP/1.1 200 OK\r\n").count(), 3, "{answers}");
    assert_eq!(answers.matches("\r\n\r\n1048576").count(), 3, "{answers}");
}
