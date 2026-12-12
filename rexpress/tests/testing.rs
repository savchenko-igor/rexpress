use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use rexpress::{HttpServer, MemorySessionStore, json, testing::TestClient};

fn hello_server() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/hello", |req, res| {
        let name = req.query_param("name").unwrap_or_else(|| "world".to_owned());
        res.text(format!("hello, {name}"));
    });
    server
}

#[test]
fn get_returns_status_headers_and_body_without_transport_headers() {
    let client = TestClient::new(hello_server());
    let res = client.get("/hello?name=bob").send();

    res.expect_status(200).expect_header("content-type", "text/plain; charset=utf-8");
    assert_eq!(res.text(), "hello, bob");
    for transport in ["date", "server", "connection", "content-length", "transfer-encoding"] {
        assert_eq!(res.header(transport), None, "{transport}");
    }
}

#[test]
fn bodies_reach_the_handler_as_text_json_and_form() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.post("/echo", |req, res| {
        let content_type = req.header("content-type").unwrap_or("-").to_owned();
        res.text(format!("{} {content_type} {}", req.method, req.body_str()));
    });
    server.post("/form", |req, res| {
        let form = req.form();
        res.text(format!("{}|{}", form["name"], form["note"]));
    });
    let client = TestClient::new(server);

    assert_eq!(client.post("/echo").body("raw text").send().text(), "POST - raw text");
    assert_eq!(client.post("/echo").json_text(r#"{"a":1}"#).send().text(), r#"POST application/json {"a":1}"#);
    let res = client.post("/echo").header("Content-Type", "application/merge-patch+json").json_text("{}").send();
    assert_eq!(res.text(), "POST application/merge-patch+json {}");

    let res = client.post("/form").form([("name", "alice smith"), ("note", "a&b=c")]).send();
    assert_eq!(res.text(), "alice smith|a&b=c");
}

#[test]
fn head_204_and_304_have_no_body() {
    let mut server = hello_server();
    server.post("/nothing", |_req, res| res.status(204).text("dropped"));
    server.get("/cached", |_req, res| res.status(304).text("dropped"));
    let client = TestClient::new(server);

    let head = client.head("/hello").send();
    head.expect_status(200).expect_header("content-type", "text/plain; charset=utf-8");
    assert!(head.body().is_empty());

    for res in [client.post("/nothing").send(), client.get("/cached").send()] {
        assert!(res.body().is_empty(), "{res:?}");
        assert_eq!(res.header("content-type"), None, "{res:?}");
    }
}

#[test]
fn requests_go_through_the_parser_and_its_limits() {
    let mut server = hello_server();
    server.get("/café", |req, res| res.text(req.path.clone()));
    let client = TestClient::new(server);

    assert_eq!(client.get("/caf%C3%A9").send().text(), "/café");
    assert_eq!(client.get("//caf%C3%A9").send().text(), "/café");

    let res = client.get("/x/../hello").send();
    res.expect_status(400);
    assert_eq!(res.text(), "Bad Request");

    client.post("/hello").body(vec![b'x'; 1024 * 1024 + 1]).send().expect_status(413);
    client.get("/hello").header("X-Long", &"x".repeat(9000)).send().expect_status(431);
    client.get("/hello").header("Bad Header", "x").send().expect_status(400);
}

#[test]
fn middleware_404_405_and_options_work_as_on_the_network() {
    let mut server = hello_server();
    server.use_middleware("/", |req, res, next| {
        next.run(req, res);
        res.set_header("X-Seen", "yes");
    });
    let client = TestClient::new(server);

    client.get("/missing").send().expect_status(404).expect_header("x-seen", "yes");
    client.post("/hello").send().expect_status(405).expect_header("allow", "GET, HEAD, OPTIONS");
    client.options("/hello").send().expect_status(204).expect_header("allow", "GET, HEAD, OPTIONS");
}

fn session_server() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.enable_sessions(MemorySessionStore::new(), 60);
    server.post("/login", |req, res| {
        let name = req.body_str().trim().to_owned();
        let mut session = req.session().unwrap();
        session.regenerate_id().unwrap();
        session.set(("user", name)).unwrap();
        res.text("ok");
    });
    server.get("/me", |req, res| {
        let session = req.existing_session().unwrap();
        match session.as_ref().and_then(|s| s.get("user")) {
            Some(user) => res.json_text(format!(r#"{{"user":"{}"}}"#, json::escape(user))),
            None => res.status(401).json_text(r#"{"error":"not logged in"}"#),
        }
    });
    server.post("/logout", |req, res| {
        if let Some(mut session) = req.existing_session().unwrap() {
            session.destroy().unwrap();
        }
        res.text("bye");
    });
    server
}

#[test]
fn an_agent_keeps_cookies_like_a_browser() {
    let client = TestClient::new(session_server());
    let browser = client.agent();

    let login = browser.post("/login").body("alice").send();
    login.expect_status(200);
    let sid = login.cookie("SID").expect("login sets the session cookie").to_owned();
    assert_eq!(browser.cookie("SID"), Some(sid));

    let me = browser.get("/me").send();
    me.expect_status(200);
    assert_eq!(me.json().get("user").and_then(|v| v.as_str()), Some("alice"));

    let logout = browser.post("/logout").send();
    assert_eq!(logout.cookie("SID"), Some(""), "logout clears the cookie");
    assert_eq!(browser.cookie("SID"), None);
    browser.get("/me").send().expect_status(401);
}

#[test]
fn a_plain_client_and_a_second_agent_have_no_session() {
    let client = TestClient::new(session_server());
    client.post("/login").body("alice").send().expect_status(200);
    client.get("/me").send().expect_status(401);

    let alice = client.agent();
    let bob = client.agent();
    alice.post("/login").body("alice").send();
    bob.post("/login").body("bob").send();
    assert_eq!(alice.get("/me").send().json().get("user").and_then(|v| v.as_str()), Some("alice"));
    assert_eq!(bob.get("/me").send().json().get("user").and_then(|v| v.as_str()), Some("bob"));
}

#[test]
fn cookies_given_to_a_request_are_sent() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/theme", |req, res| {
        res.text(format!("{} {}", req.cookie("theme").unwrap_or("-"), req.cookie("lang").unwrap_or("-")));
    });
    server.post("/theme", |_req, res| {
        res.set_header("Set-Cookie", "theme=dark; Path=/; Max-Age=3600");
    });
    let client = TestClient::new(server);

    assert_eq!(client.get("/theme").cookie("theme", "light").cookie("lang", "en").send().text(), "light en");

    let browser = client.agent();
    browser.post("/theme").send();
    assert_eq!(browser.get("/theme").send().text(), "dark -");
    assert_eq!(browser.get("/theme").cookie("theme", "light").send().text(), "light -");
    assert_eq!(browser.get("/theme").header("Cookie", "lang=uk").send().text(), "dark uk");
}

fn temp_file(name: &str, contents: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rexpress-testing-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn file_and_stream_bodies_are_read_whole() {
    let path = temp_file("notes.txt", "0123456789");
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/file", move |_req, res| res.send_file(&path).unwrap());
    server.get("/stream", |_req, res| res.stream((1..=3).map(|n| format!("line {n}\n"))));
    let client = TestClient::new(server);

    let file = client.get("/file").send();
    file.expect_status(200).expect_header("content-type", "text/plain; charset=utf-8");
    assert_eq!(file.text(), "0123456789");

    let range = client.get("/file").header("Range", "bytes=2-4").send();
    range.expect_status(206).expect_header("content-range", "bytes 2-4/10");
    assert_eq!(range.text(), "234");

    assert_eq!(client.get("/stream").send().text(), "line 1\nline 2\nline 3\n");
}

#[test]
fn gzip_only_when_the_request_asks_for_it() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/big", |_req, res| res.text("rexpress ".repeat(200)));
    let client = TestClient::new(server);

    let plain = client.get("/big").send();
    assert_eq!(plain.header("content-encoding"), None);
    assert_eq!(plain.text(), "rexpress ".repeat(200));

    let packed = client.get("/big").header("Accept-Encoding", "gzip").send();
    packed.expect_header("content-encoding", "gzip");
    assert_eq!(&packed.body()[..2], [0x1f, 0x8b]);
    assert!(packed.body().len() < 1800);
}

#[test]
fn the_worker_start_hook_runs_once_as_worker_0() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&started);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.on_worker_start(move |worker| log.lock().unwrap().push(worker));
    server.get("/worker", |req, res| res.text(req.worker().to_string()));

    let client = TestClient::new(server);
    assert_eq!(*started.lock().unwrap(), [0]);
    assert_eq!(client.get("/worker").send().text(), "0");
    assert_eq!(*started.lock().unwrap(), [0]);
}

#[test]
fn a_panic_in_a_handler_is_a_500() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/boom", |_req, _res| panic!("boom"));
    let client = TestClient::new(server);

    let res = client.get("/boom").send();
    res.expect_status(500).expect_header("content-type", "application/json");
    assert_eq!(res.text(), r#"{"error":"internal server error"}"#);
}

#[test]
fn the_websocket_handshake_answer_is_visible() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.register_websocket("/ws", |_ws, _event| {});
    let client = TestClient::new(server);

    let res = client
        .get("/ws")
        .header("Upgrade", "websocket")
        .header("Connection", "Upgrade")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send();
    res.expect_status(101).expect_header("sec-websocket-accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    client.get("/ws").send().expect_status(426);
}

#[test]
#[should_panic(expected = "GET /me: expected status 200, got 401\nbody: {\"error\":\"not logged in\"}")]
fn a_wrong_status_shows_the_request_and_the_body() {
    TestClient::new(session_server()).get("/me").send().expect_status(200);
}

#[test]
#[should_panic(expected = "GET /hello: expected header content-type: application/json, got content-type: text/plain")]
fn a_wrong_header_shows_the_actual_value() {
    TestClient::new(hello_server()).get("/hello").send().expect_header("content-type", "application/json");
}

#[test]
#[should_panic(expected = "GET /hello: the body is not JSON")]
fn json_of_a_text_body_fails_with_the_body() {
    TestClient::new(hello_server()).get("/hello").send().json();
}
