use std::{fs, panic, thread, time::Duration};

use rexpress::{
    HttpServer,
    middleware::{
        BasicAuth, Cors, DigestAuth, basic_auth, content_security_policy, cors, digest_auth, hsts, logger,
        rate_limit, security_headers,
    },
    testing::{TestClient, TestResponse},
};

fn values<'a>(res: &'a TestResponse, name: &str) -> Vec<&'a str> {
    res.headers().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v).collect()
}

fn varies_on(res: &TestResponse, name: &str) -> bool {
    values(res, "vary").iter().flat_map(|value| value.split(',')).any(|v| v.trim().eq_ignore_ascii_case(name))
}

fn panic_message(f: impl FnOnce()) -> String {
    let payload = panic::catch_unwind(panic::AssertUnwindSafe(f)).expect_err("no panic");
    payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string())).unwrap()
}

#[test]
fn the_logger_leaves_the_answer_as_it_is() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", logger());
    server.get("/hello", |_req, res| res.status(201).set_header("X-Name", "ann").text("hello"));
    let client = TestClient::new(server);

    let res = client.get("/hello").send();
    res.expect_status(201).expect_header("x-name", "ann");
    assert_eq!(res.text(), "hello");
    client.get("/missing").send().expect_status(404);
}

#[test]
fn security_headers_reach_pages_files_and_404_and_a_handler_can_change_them() {
    let dir = std::env::temp_dir().join(format!("rexpress-bundled-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("style.css"), "body {}").unwrap();
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", security_headers());
    server.get("/", |_req, res| res.text("home"));
    server.get("/embed", |_req, res| res.set_header("X-Frame-Options", "DENY").text("embed"));
    server.serve_static("/static", &dir);
    let client = TestClient::new(server);

    for path in ["/", "/static/style.css", "/missing"] {
        client
            .get(path)
            .send()
            .expect_header("x-content-type-options", "nosniff")
            .expect_header("x-frame-options", "SAMEORIGIN")
            .expect_header("referrer-policy", "no-referrer");
    }
    let embed = client.get("/embed").send();
    assert_eq!(values(&embed, "x-frame-options"), ["DENY"]);
}

#[test]
fn hsts_and_content_security_policy_set_their_headers() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", hsts(365 * 24 * 60 * 60));
    server.use_middleware("/", content_security_policy("default-src 'self'"));
    server.get("/", |_req, res| res.text("home"));
    let client = TestClient::new(server);

    client
        .get("/")
        .send()
        .expect_header("strict-transport-security", "max-age=31536000")
        .expect_header("content-security-policy", "default-src 'self'");
}

#[test]
fn cors_without_origins_lets_any_site_in_and_answers_the_preflight() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/api", cors(Cors::new()));
    server.get("/api/notes", |_req, res| res.json_text("[]"));
    server.post("/api/notes", |_req, res| res.status(201).json_text("{}"));
    server.get("/page", |_req, res| res.text("page"));
    let client = TestClient::new(server);

    let notes = client.get("/api/notes").header("Origin", "https://a.example").send();
    notes.expect_status(200).expect_header("access-control-allow-origin", "*");
    assert_eq!(notes.text(), "[]");

    let preflight = client
        .options("/api/notes")
        .header("Origin", "https://a.example")
        .header("Access-Control-Request-Method", "POST")
        .header("Access-Control-Request-Headers", "content-type, x-token")
        .send();
    preflight
        .expect_status(204)
        .expect_header("access-control-allow-origin", "*")
        .expect_header("access-control-allow-methods", "GET, HEAD, PUT, PATCH, POST, DELETE")
        .expect_header("access-control-allow-headers", "content-type, x-token");
    assert!(varies_on(&preflight, "Access-Control-Request-Headers"));

    client.options("/api/notes").send().expect_status(204).expect_header("allow", "GET, HEAD, OPTIONS, POST");
    let page = client.get("/page").header("Origin", "https://a.example").send();
    assert_eq!(page.header("access-control-allow-origin"), None);
}

#[test]
fn cors_with_origins_answers_only_them_and_sends_credentials_to_them() {
    let options = Cors::new()
        .origin("https://app.example.com")
        .origin("http://localhost:5173")
        .methods(&["GET", "POST"])
        .headers(&["Content-Type"])
        .credentials();
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", cors(options));
    server.get("/me", |_req, res| res.json_text(r#"{"name":"ann"}"#));
    let client = TestClient::new(server);

    let me = client.get("/me").header("Origin", "http://localhost:5173").send();
    me.expect_status(200)
        .expect_header("access-control-allow-origin", "http://localhost:5173")
        .expect_header("access-control-allow-credentials", "true");
    assert!(varies_on(&me, "Origin"));

    let other = client.get("/me").header("Origin", "https://evil.example").send();
    other.expect_status(200);
    assert_eq!(other.header("access-control-allow-origin"), None);
    assert_eq!(other.header("access-control-allow-credentials"), None);
    assert!(varies_on(&other, "Origin"));

    client
        .options("/me")
        .header("Origin", "https://app.example.com")
        .header("Access-Control-Request-Method", "POST")
        .send()
        .expect_status(204)
        .expect_header("access-control-allow-origin", "https://app.example.com")
        .expect_header("access-control-allow-methods", "GET, POST")
        .expect_header("access-control-allow-headers", "Content-Type");

    let refused = client
        .options("/me")
        .header("Origin", "https://evil.example")
        .header("Access-Control-Request-Method", "POST")
        .send();
    refused.expect_status(204).expect_header("allow", "GET, HEAD, OPTIONS");
    assert_eq!(refused.header("access-control-allow-origin"), None);
}

#[test]
fn cors_exposes_headers_to_the_page_and_lets_the_browser_keep_the_preflight() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", cors(Cors::new().expose(&["Location", "X-Total-Count"]).max_age(600)));
    server.post("/todos", |_req, res| res.status(201).set_header("Location", "/todos/1").json_text("{}"));
    let client = TestClient::new(server);

    let created = client.post("/todos").header("Origin", "https://a.example").send();
    created.expect_status(201).expect_header("access-control-expose-headers", "Location, X-Total-Count");
    assert_eq!(created.header("access-control-max-age"), None);

    let preflight = client
        .options("/todos")
        .header("Origin", "https://a.example")
        .header("Access-Control-Request-Method", "POST")
        .send();
    preflight.expect_status(204).expect_header("access-control-max-age", "600");
    assert_eq!(preflight.header("access-control-expose-headers"), None);
}

#[test]
fn rate_limit_answers_429_after_the_limit() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/api", rate_limit(3, 60));
    server.get("/api/notes", |_req, res| res.json_text("[]"));
    server.get("/page", |_req, res| res.text("page"));
    let client = TestClient::new(server);

    for remaining in ["2", "1", "0"] {
        client
            .get("/api/notes")
            .send()
            .expect_status(200)
            .expect_header("ratelimit-limit", "3")
            .expect_header("ratelimit-remaining", remaining)
            .expect_header("ratelimit-reset", "60");
    }
    let refused = client.get("/api/notes").send();
    refused
        .expect_status(429)
        .expect_header("retry-after", "60")
        .expect_header("ratelimit-remaining", "0")
        .expect_header("content-type", "application/json");
    assert_eq!(refused.text(), r#"{"error":"too many requests"}"#);

    let page = client.get("/page").send();
    page.expect_status(200);
    assert_eq!(page.header("ratelimit-limit"), None);
}

#[test]
fn each_client_address_has_its_own_count() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_trusted_proxies(["127.0.0.1"]);
    server.use_middleware("/", rate_limit(1, 60));
    server.get("/", |req, res| res.text(req.ip().to_string()));
    let client = TestClient::new(server);

    let from = |ip: &str| client.get("/").header("X-Forwarded-For", ip).send();
    assert_eq!(from("203.0.113.7").text(), "203.0.113.7");
    assert_eq!(from("203.0.113.8").text(), "203.0.113.8");
    from("203.0.113.7").expect_status(429);
    from("203.0.113.8").expect_status(429);
}

#[test]
fn the_count_starts_again_when_the_window_ends() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", rate_limit(1, 1));
    server.get("/", |_req, res| res.text("ok"));
    let client = TestClient::new(server);

    client.get("/").send().expect_status(200);
    client.get("/").send().expect_status(429).expect_header("retry-after", "1");
    thread::sleep(Duration::from_millis(1100));
    client.get("/").send().expect_status(200);
}

#[test]
fn mistakes_in_bundled_middleware_panic_at_startup() {
    assert_eq!(
        panic_message(|| _ = cors(Cors::new().credentials())),
        r#"cors: credentials need a list of origins, such as Cors::new().origin("https://app.example.com")"#
    );
    assert_eq!(panic_message(|| _ = rate_limit(0, 60)), "rate_limit: the limit and the window must be above 0");
    assert_eq!(panic_message(|| _ = rate_limit(10, 0)), "rate_limit: the limit and the window must be above 0");
    assert_eq!(
        panic_message(|| _ = basic_auth(BasicAuth::new("Files"))),
        r#"basic_auth: add a user or a check, such as BasicAuth::new("Files").user("ann", "secret")"#
    );
    assert_eq!(
        panic_message(|| _ = digest_auth(DigestAuth::new("Files"))),
        r#"digest_auth: add a user, such as DigestAuth::new("Files").user("ann", "secret")"#
    );
    assert_eq!(
        panic_message(|| _ = DigestAuth::new("Files").user_hash("bob", "secret")),
        r#"digest_auth: the hash of bob is md5("bob:Files:password") in 32 hex digits"#
    );
}

#[test]
fn basic_auth_asks_for_a_user_and_lets_the_right_one_in() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/files", basic_auth(BasicAuth::new(r#"Files "home""#).user("ann", "secret")));
    server.get("/files", |req, res| res.text(format!("hi {}", req.locals.get::<String>("user").unwrap())));
    server.get("/open", |_req, res| res.text("open"));
    let client = TestClient::new(server);

    let asked = client.get("/files").send();
    asked.expect_status(401).expect_header("www-authenticate", r#"Basic realm="Files \"home\"", charset="UTF-8""#);
    assert_eq!(asked.text(), r#"{"error":"unauthorized"}"#);
    for wrong in ["Basic YW5uOndyb25n", "Bearer YW5uOnNlY3JldA==", "Basic !!!", "Basic"] {
        client.get("/files").header("Authorization", wrong).send().expect_status(401);
    }
    assert_eq!(client.get("/files").header("Authorization", "Basic YW5uOnNlY3JldA==").send().text(), "hi ann");
    assert_eq!(client.get("/open").send().text(), "open");
}

#[test]
fn digest_auth_asks_for_a_user_and_lets_the_right_one_in() {
    let mut server = HttpServer::new("127.0.0.1:0");
    let bob = "6b6b0713ee9010cb74fed2cd694bf47c";
    let users = DigestAuth::new(r#"Files "home""#).user("ann", "secret").user_hash("bob", bob);
    server.use_middleware("/files", digest_auth(users));
    server.get("/files", |req, res| res.text(format!("hi {}", req.locals.get::<String>("user").unwrap())));
    server.get("/open", |_req, res| res.text("open"));
    let client = TestClient::new(server);

    let asked = client.get("/files").send();
    asked.expect_status(401);
    assert_eq!(asked.text(), r#"{"error":"unauthorized"}"#);
    let challenge = asked.header("www-authenticate").unwrap();
    let (start, end) = (r#"Digest realm="Files \"home\"", nonce=""#, r#"", algorithm=MD5, qop="auth""#);
    assert!(challenge.starts_with(start) && challenge.ends_with(end), "{challenge}");
    assert_eq!(challenge.len(), start.len() + 64 + end.len());

    assert_eq!(client.get("/files").digest_auth("ann", "secret").send().text(), "hi ann");
    assert_eq!(client.get("/files").digest_auth("bob", "pw").send().text(), "hi bob");
    client.get("/files").digest_auth("ann", "wrong").send().expect_status(401);
    client.get("/files").digest_auth("eve", "secret").send().expect_status(401);
    client.get("/files").header("Authorization", "Basic YW5uOnNlY3JldA==").send().expect_status(401);
    assert_eq!(client.get("/open").send().text(), "open");
}

#[test]
fn basic_auth_asks_the_app_for_users_it_does_not_list() {
    let mut server = HttpServer::new("127.0.0.1:0");
    let check = |user: &str, password: &str| user == "анна" && password == "пароль";
    server.use_middleware("/", basic_auth(BasicAuth::new("Admin").user("bob", "pw").check(check)));
    server.get("/", |req, res| res.text(req.locals.get::<String>("user").unwrap().clone()));
    let client = TestClient::new(server);

    let as_user = |header: &str| client.get("/").header("Authorization", header).send();
    assert_eq!(as_user("Basic 0LDQvdC90LA60L/QsNGA0L7Qu9GM").text(), "анна");
    assert_eq!(as_user("Basic Ym9iOnB3").text(), "bob");
    as_user("Basic YW5uOnNlY3JldA==").expect_status(401);
}
