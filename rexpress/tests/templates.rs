use std::{fs, panic, path::PathBuf};

use rexpress::{
    HttpError, HttpServer, ViewEngine,
    json::{self, Value},
    testing::TestClient,
};

fn views(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rexpress-views-{name}-{}", std::process::id()));
    for (file, text) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    dir
}

fn data(text: &str) -> Value {
    json::parse(text).unwrap()
}

fn panic_message(f: impl FnOnce()) -> String {
    let payload = panic::catch_unwind(panic::AssertUnwindSafe(f)).expect_err("no panic");
    payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string())).unwrap()
}

#[test]
fn res_render_fills_a_view_with_escaped_values() {
    let page = "<h1>Hello, {{ user.name }}</h1>\n<p>{{visits}} visits{{error}}</p>\n";
    let dir = views("fill", &[("account.html", page)]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_views(&dir);
    server.get("/account", |_req, res| {
        res.render("account", data(r#"{"user":{"name":"<b>Ann</b>"},"visits":3,"error":null}"#))
    });
    let client = TestClient::new(server);

    let res = client.get("/account").send();
    res.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    assert_eq!(res.text(), "<h1>Hello, &lt;b&gt;Ann&lt;/b&gt;</h1>\n<p>3 visits</p>\n");
}

#[cfg(feature = "serde")]
#[test]
fn a_struct_is_the_data_of_a_view() {
    #[derive(serde::Serialize)]
    struct User<'a> {
        login: &'a str,
        name: &'a str,
        admin: bool,
    }

    let dir = views("struct", &[("user.html", "<p>{{name}} ({{login}}), admin: {{admin}}</p>")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_views(&dir);
    server.get("/me", |_req, res| res.render("user", &User { login: "ann", name: "Ann \"A\"", admin: false }));
    let client = TestClient::new(server);

    assert_eq!(client.get("/me").send().text(), "<p>Ann &quot;A&quot; (ann), admin: false</p>");
}

#[test]
fn views_in_folders_and_the_status_of_the_answer() {
    let dir = views("folders", &[("admin/users.html", "<p>{{count}} users</p>"), ("login.html", "<p>{{error}}</p>")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_views(&dir);
    server.get("/admin", |_req, res| res.render("admin/users", data(r#"{"count":2}"#)));
    server.post("/login", |_req, res| res.status(401).render("login.html", data(r#"{"error":"Wrong password"}"#)));
    let client = TestClient::new(server);

    assert_eq!(client.get("/admin").send().text(), "<p>2 users</p>");
    let login = client.post("/login").send();
    login.expect_status(401);
    assert_eq!(login.text(), "<p>Wrong password</p>");
}

#[test]
fn a_missing_view_or_value_is_a_500_with_the_reason_for_the_log() {
    let dir = views("missing", &[("page.html", "<p>{{name}}</p>"), ("list.html", "{{items}}")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_views(&dir);
    server.on_error(|error, _req, res| res.status(error.status()).text(error.to_string()));
    server.get("/view", |_req, res| res.render("nope", data("{}")));
    server.get("/value", |_req, res| res.render("page", data(r#"{"nmae":"Ann"}"#)));
    server.get("/list", |_req, res| res.render("list", data(r#"{"items":[1,2]}"#)));
    let client = TestClient::new(server);

    let view = client.get("/view").send();
    view.expect_status(500);
    assert_eq!(view.text(), format!("no view \"nope\" in {}", dir.display()));
    assert_eq!(client.get("/value").send().text(), r#"view "page": no value for {{name}}"#);
    assert_eq!(client.get("/list").send().text(), r#"view "list": {{items}} is a list, not text"#);
}

#[test]
fn render_without_views_is_a_500_that_tells_the_client_nothing() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/", |_req, res| res.render("home", data("{}")));
    let client = TestClient::new(server);
    let res = client.get("/").send();
    res.expect_status(500);
    assert_eq!(res.text(), r#"{"error":"internal server error"}"#);

    let mut server = HttpServer::new("127.0.0.1:0");
    server.on_error(|error, _req, res| res.status(error.status()).text(error.to_string()));
    server.get("/", |_req, res| res.render("home", data("{}")));
    let client = TestClient::new(server);
    assert_eq!(
        client.get("/").send().text(),
        "res.render: the app has no views; add them with server.set_views(dir)"
    );
}

#[test]
fn an_app_can_bring_its_own_engine() {
    struct Shout;

    impl ViewEngine for Shout {
        fn render(&self, view: &str, data: Value) -> Result<String, HttpError> {
            let name = data.get("name").and_then(Value::as_str).ok_or_else(|| HttpError::bad_request("no name"))?;
            Ok(format!("<p>{view}: {}!</p>", name.to_uppercase()))
        }
    }

    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_view_engine(Shout);
    server.get("/hi", |_req, res| res.render("greeting", data(r#"{"name":"ann"}"#)));
    server.get("/nobody", |_req, res| res.render("greeting", data("{}")));
    let client = TestClient::new(server);

    let hi = client.get("/hi").send();
    hi.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    assert_eq!(hi.text(), "<p>greeting: ANN!</p>");
    let nobody = client.get("/nobody").send();
    nobody.expect_status(400);
    assert_eq!(nobody.text(), r#"{"error":"no name"}"#);
}

#[test]
fn mistakes_in_views_panic_at_startup() {
    let missing = std::env::temp_dir().join("rexpress-views-that-are-not-there");
    let message = panic_message(|| HttpServer::new("127.0.0.1:0").set_views(&missing));
    assert!(message.starts_with(&format!("set_views: cannot read {}: ", missing.display())), "{message}");

    let dir = views("broken", &[("ok.html", "<p>{{name}}</p>"), ("broken.html", "<p>\n{{name</p>")]);
    assert_eq!(
        panic_message(|| HttpServer::new("127.0.0.1:0").set_views(&dir)),
        format!("set_views: {}: line 2: {{{{ without }}}}", dir.join("broken.html").display())
    );
}
