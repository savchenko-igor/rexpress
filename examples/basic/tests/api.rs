use basic::app;
use rexpress::{
    MemorySessionStore, json,
    testing::{TestAgent, TestClient},
};

fn client() -> TestClient {
    TestClient::new(app(MemorySessionStore::new()))
}

#[test]
fn status_is_json() {
    let res = client().get("/api/status").send();
    res.expect_status(200).expect_header("content-type", "application/json");

    let status = res.json();
    assert_eq!(status.get("status").and_then(|v| v.as_str()), Some("ok"));
    assert_eq!(status.get("worker").and_then(|v| v.as_f64()), Some(0.0));
}

#[test]
fn users_are_listed() {
    let res = client().get("/api/users").send();
    res.expect_status(200);
    assert_eq!(res.json(), json::parse(r#"[{"id":1,"name":"alice"},{"id":2,"name":"bob"}]"#).unwrap());
}

#[test]
fn a_user_is_found_by_id() {
    let client = client();

    let res = client.get("/api/users/2").send();
    res.expect_status(200);
    assert_eq!(res.json(), json::parse(r#"{"id":2,"name":"bob"}"#).unwrap());

    for path in ["/api/users/3", "/api/users/bob"] {
        let missing = client.get(path).send();
        missing.expect_status(404);
        assert_eq!(missing.text(), r#"{"error":"no such user"}"#, "{path}");
    }
}

#[test]
fn stream_sends_ten_thousand_lines() {
    let res = client().get("/api/stream").send();
    res.expect_status(200).expect_header("content-type", "application/x-ndjson");

    let text = res.text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 10_000);
    assert_eq!(lines[9_999], r#"{"n":10000,"square":100000000}"#);
}

#[test]
fn pages_and_static_files_are_served() {
    let client = client();

    let home = client.get("/").send();
    home.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    assert!(home.text().contains("<h1>Hello from Rust</h1>"));

    let css = client.get("/static/style.css").send();
    css.expect_status(200).expect_header("content-type", "text/css; charset=utf-8");

    let missing = client.get("/no-such-page").send();
    missing.expect_status(404);
    assert!(missing.text().contains("<title>404 - Not Found</title>"));
}

#[test]
fn static_files_are_gzipped_only_when_asked() {
    let client = client();

    let packed = client.get("/static/style.css").header("Accept-Encoding", "gzip").send();
    packed.expect_status(200).expect_header("content-encoding", "gzip");

    let plain = client.get("/static/style.css").send();
    assert_eq!(plain.header("content-encoding"), None);
    assert!(plain.body().len() > packed.body().len());
}

#[test]
fn me_without_login_is_401() {
    let res = client().get("/api/me").send();
    res.expect_status(401);
    assert_eq!(res.text(), r#"{"error":"not logged in"}"#);
}

#[test]
fn account_without_login_goes_to_the_login_page() {
    client().get("/account").send().expect_status(303).expect_header("location", "/login");
}

#[test]
fn an_empty_name_is_rejected() {
    let res = client().post("/api/login").body("  ").send();
    res.expect_status(400);
    assert_eq!(res.text(), r#"{"error":"empty name"}"#);
}

#[test]
fn login_me_logout() {
    let client = client();
    let browser = client.agent();

    let login = browser.post("/api/login").body("alice").send();
    login.expect_status(200);
    assert_eq!(login.text(), r#"{"user":"alice"}"#);

    let me = browser.get("/api/me").send();
    me.expect_status(200);
    assert_eq!(me.json().get("user").and_then(|v| v.as_str()), Some("alice"));

    browser.get("/login").send().expect_status(303).expect_header("location", "/account");
    let account = browser.get("/account").send();
    account.expect_status(200);
    assert!(account.text().contains("Hello, alice"));

    browser.post("/api/logout").send().expect_status(200);
    browser.get("/api/me").send().expect_status(401);
    browser.get("/account").send().expect_status(303).expect_header("location", "/login");
}

fn visits(browser: &TestAgent) -> Option<f64> {
    browser.get("/api/visits").send().json().get("visits").and_then(|v| v.as_f64())
}

#[test]
fn visits_are_counted_per_browser() {
    let client = client();
    let first = client.agent();
    let second = client.agent();

    assert_eq!(visits(&first), Some(1.0));
    assert_eq!(visits(&first), Some(2.0));
    assert_eq!(visits(&second), Some(1.0));
}

#[test]
fn a_name_with_markup_is_escaped_in_json_and_html() {
    let client = client();
    let browser = client.agent();
    let name = r#"<b>"bob"</b>"#;

    browser.post("/api/login").body(name).send().expect_status(200);

    let me = browser.get("/api/me").send();
    assert_eq!(me.json().get("user").and_then(|v| v.as_str()), Some(name));

    let account = browser.get("/account").send().text().into_owned();
    assert!(account.contains("&lt;b&gt;&quot;bob&quot;&lt;/b&gt;"), "{account}");
    assert!(!account.contains(name));
}
