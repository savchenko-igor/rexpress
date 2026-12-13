use std::{fs, panic, path::PathBuf};

use rexpress::{HttpServer, testing::TestClient};

const PAGE: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

fn site(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rexpress-static-{}-{name}", std::process::id()));
    for (path, contents) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn panic_message(f: impl FnOnce()) -> String {
    let payload = panic::catch_unwind(panic::AssertUnwindSafe(f)).expect_err("no panic");
    payload.downcast_ref::<String>().cloned().unwrap_or_default()
}

#[test]
fn files_are_served_under_the_prefix_of_serve_static() {
    let dir = site("prefix", &[("app.js", "console.log(1)"), ("docs/index.html", "<h1>docs</h1>")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/assets", &dir);
    let client = TestClient::new(server);

    let js = client.get("/assets/app.js").send();
    js.expect_status(200).expect_header("content-type", "text/javascript; charset=utf-8");
    assert_eq!(js.text(), "console.log(1)");
    assert_eq!(client.get("/assets/docs/").send().text(), "<h1>docs</h1>");
    client.head("/assets/app.js").send().expect_status(200);
    client.get("/app.js").send().expect_status(404);
    client.get("/assets/missing.js").send().expect_status(404);
    client.post("/assets/app.js").send().expect_status(405).expect_header("allow", "GET, HEAD, OPTIONS");
    client.options("/assets/app.js").send().expect_status(204).expect_header("allow", "GET, HEAD, OPTIONS");
}

#[test]
fn directories_are_tried_in_the_order_of_the_calls() {
    let first = site("first", &[("app.js", "first"), ("assets/logo.svg", "<svg>first</svg>")]);
    let second = site("second", &[("app.js", "second"), ("extra.txt", "only in second")]);
    let assets = site("assets", &[("logo.svg", "<svg>assets</svg>")]);

    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/", &first);
    server.serve_static("/", &second);
    server.serve_static("/assets", &assets);
    let client = TestClient::new(server);
    assert_eq!(client.get("/app.js").send().text(), "first");
    assert_eq!(client.get("/extra.txt").send().text(), "only in second");
    assert_eq!(client.get("/assets/logo.svg").send().text(), "<svg>first</svg>");

    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/assets", &assets);
    server.serve_static("/", &first);
    let client = TestClient::new(server);
    assert_eq!(client.get("/assets/logo.svg").send().text(), "<svg>assets</svg>");
}

#[test]
fn exact_routes_come_before_files_and_files_before_routes_with_parameters() {
    let dir = site("routes", &[("about", "about file"), ("users/7", "file 7"), ("style.css", "body {}")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/about", |_req, res| res.text("about route"));
    server.get("/users/:id", |req, res| res.text(format!("user {}", req.params["id"])));
    server.serve_static("/", &dir);
    let client = TestClient::new(server);

    assert_eq!(client.get("/about").send().text(), "about route");
    assert_eq!(client.get("/users/7").send().text(), "file 7");
    assert_eq!(client.get("/users/8").send().text(), "user 8");
    client.post("/users/7").send().expect_status(405).expect_header("allow", "GET, HEAD, OPTIONS");
    client.post("/style.css").send().expect_status(405).expect_header("allow", "GET, HEAD, OPTIONS");
    client.post("/nothing").send().expect_status(404);
}

#[test]
fn a_prefix_of_serve_static_keeps_its_paths_from_routes_with_parameters() {
    let dir = site("owned", &[("app.js", "js")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/assets", &dir);
    server.get("/assets/version", |_req, res| res.text("v1"));
    server.get("/*path", |req, res| res.text(format!("page {}", req.params["path"])));
    let client = TestClient::new(server);

    assert_eq!(client.get("/assets/app.js").send().text(), "js");
    assert_eq!(client.get("/assets/version").send().text(), "v1");
    client.get("/assets/missing.js").send().expect_status(404);
    assert_eq!(client.get("/assets").send().text(), "page assets");
    assert_eq!(client.get("/about").send().text(), "page about");
}

#[test]
fn max_age_lets_the_browser_keep_a_file() {
    let assets = site("cached", &[("app.js", "js")]);
    let public = site("not-cached", &[("index.html", "<h1>home</h1>")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/assets", &assets).max_age(24 * 60 * 60);
    server.serve_static("/", &public);
    let client = TestClient::new(server);

    let js = client.get("/assets/app.js").send();
    js.expect_status(200).expect_header("cache-control", "public, max-age=86400");
    let etag = js.header("etag").unwrap();
    client
        .get("/assets/app.js")
        .header("If-None-Match", etag)
        .send()
        .expect_status(304)
        .expect_header("cache-control", "public, max-age=86400");
    client.get("/").send().expect_status(200).expect_header("cache-control", "no-cache");
}

#[test]
fn the_fallback_answers_page_requests_that_match_no_file_or_route() {
    let dir = site("spa", &[("index.html", "<h1>app</h1>"), ("app.js", "js")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.get("/api/notes", |_req, res| res.json_text("[]"));
    server.serve_static("/", &dir).fallback("index.html");
    let client = TestClient::new(server);

    let page = client.get("/notes/7").header("Accept", PAGE).send();
    page.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    assert_eq!(page.text(), "<h1>app</h1>");
    client.get("/notes/7").header("Accept", "*/*").send().expect_status(200);
    client.head("/notes/7").header("Accept", PAGE).send().expect_status(200);
    assert_eq!(client.get("/app.js").header("Accept", PAGE).send().text(), "js");
    assert_eq!(client.get("/api/notes").header("Accept", PAGE).send().text(), "[]");

    client.get("/notes/7").send().expect_status(404);
    client.get("/notes/7").header("Accept", "application/json, text/plain, */*").send().expect_status(404);
    client.get("/missing.js").header("Accept", PAGE).send().expect_status(404);
    client.post("/notes/7").header("Accept", PAGE).send().expect_status(404);
}

#[test]
fn the_fallback_of_a_prefix_answers_only_under_it() {
    let dir = site("admin", &[("index.html", "<h1>admin</h1>")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/admin", &dir).fallback("index.html");
    let client = TestClient::new(server);

    assert_eq!(client.get("/admin/users/7").header("Accept", PAGE).send().text(), "<h1>admin</h1>");
    client.get("/users/7").header("Accept", PAGE).send().expect_status(404);
}

#[test]
fn the_404_page_comes_from_the_first_directory_that_has_one() {
    let plain = site("no-404", &[("a.txt", "a")]);
    let first = site("first-404", &[("404.html", "<h1>first</h1>")]);
    let second = site("second-404", &[("404.html", "<h1>second</h1>")]);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/plain", &plain);
    server.serve_static("/one", &first);
    server.serve_static("/two", &second);
    let client = TestClient::new(server);

    let missing = client.get("/two/nothing").send();
    missing.expect_status(404).expect_header("content-type", "text/html; charset=utf-8");
    assert_eq!(missing.text(), "<h1>first</h1>");

    let mut server = HttpServer::new("127.0.0.1:0");
    server.serve_static("/plain", &plain);
    assert_eq!(TestClient::new(server).get("/nothing").send().text(), "<!doctype html><h1>404 Not Found</h1>");
}

#[test]
fn mistakes_in_serve_static_panic_where_they_are_made() {
    let dir = site("mistakes", &[("index.html", "<h1>home</h1>")]);
    assert_eq!(
        panic_message(|| _ = HttpServer::new("127.0.0.1:0").serve_static("assets", &dir)),
        r#"serve_static: the prefix "assets" does not start with '/'"#
    );
    assert_eq!(
        panic_message(|| _ = HttpServer::new("127.0.0.1:0").serve_static("/files/*path", &dir)),
        r#"serve_static: the prefix "/files/*path" is fixed text, and "*path" would not be a parameter"#
    );
    let message = panic_message(|| _ = HttpServer::new("127.0.0.1:0").serve_static("/", &dir).fallback("app.html"));
    assert!(message.starts_with(r#"serve_static: the fallback "app.html" is not a file in "#), "{message}");
}
