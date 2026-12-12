use std::sync::{Arc, Mutex};

use rexpress::{HttpError, HttpServer, Request, Response, testing::TestClient};

fn server() -> HttpServer {
    HttpServer::new("127.0.0.1:0")
}

#[test]
fn each_method_has_a_shorthand_and_others_use_register_handler() {
    let mut server = server();
    server
        .route("/item")
        .get(|_req, res| res.text("get"))
        .post(|_req, res| res.text("post"))
        .put(|_req, res| res.text("put"))
        .patch(|_req, res| res.text("patch"))
        .delete(|_req, res| res.text("delete"));
    server.register_handler("PROPFIND", "/item", |_req, res| res.text("propfind"));
    let client = TestClient::new(server);

    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "PROPFIND"] {
        let res = client.request(method, "/item").send();
        assert_eq!(res.text(), method.to_lowercase());
    }
    client
        .request("TRACE", "/item")
        .send()
        .expect_status(405)
        .expect_header("allow", "DELETE, GET, HEAD, OPTIONS, PATCH, POST, PROPFIND, PUT");
}

#[test]
fn head_uses_the_get_handler_unless_the_path_has_its_own() {
    let mut server = server();
    server.get("/page", |_req, res| {
        res.set_header("X-Handler", "get").text("body");
    });
    server.get("/file", |_req, res| res.text("body"));
    server.head("/file", |_req, res| {
        res.set_header("X-Handler", "head");
    });
    let client = TestClient::new(server);

    let page = client.head("/page").send();
    page.expect_status(200).expect_header("x-handler", "get");
    assert!(page.body().is_empty());
    client.head("/file").send().expect_header("x-handler", "head");
}

#[test]
fn all_takes_every_method_that_has_no_handler_of_its_own() {
    let mut server = server();
    server.all("/echo", |req, res| {
        res.set_header("X-Handler", "all").text(format!("all {}", req.method));
    });
    server.get("/echo", |_req, res| {
        res.set_header("X-Handler", "get").text("get");
    });
    let client = TestClient::new(server);

    assert_eq!(client.get("/echo").send().text(), "get");
    assert_eq!(client.delete("/echo").send().text(), "all DELETE");
    assert_eq!(client.options("/echo").send().text(), "all OPTIONS");
    client.head("/echo").send().expect_status(200).expect_header("x-handler", "get");
}

#[test]
fn options_goes_to_its_handler_and_rexpress_answers_it_otherwise() {
    let mut server = server();
    server.get("/api/users", |_req, res| res.text("users"));
    server.options("/api/users", |_req, res| {
        res.status(204).set_header("Access-Control-Allow-Methods", "GET");
    });
    server.get("/plain", |_req, res| res.text("plain"));
    let client = TestClient::new(server);

    client
        .options("/api/users")
        .send()
        .expect_status(204)
        .expect_header("access-control-allow-methods", "GET");
    client.options("/plain").send().expect_status(204).expect_header("allow", "GET, HEAD, OPTIONS");
    client.options("/missing").send().expect_status(404);
}

fn double(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let n: u64 = req.query_param("n").ok_or_else(|| HttpError::bad_request("n is missing"))?.parse()?;
    res.text((n * 2).to_string());
    Ok(())
}

#[test]
fn a_handler_can_use_question_mark() {
    let mut server = server();
    server.get("/double", double);
    server.get("/half", |req, res| {
        let n: u64 = req.query_param("n").unwrap_or_default().parse()?;
        res.text((n / 2).to_string());
        Ok(())
    });
    let client = TestClient::new(server);

    assert_eq!(client.get("/double?n=21").send().text(), "42");
    assert_eq!(client.get("/half?n=42").send().text(), "21");

    let missing = client.get("/double").send();
    missing.expect_status(400);
    assert_eq!(missing.text(), r#"{"error":"n is missing"}"#);

    let broken = client.get("/half?n=many").send();
    broken.expect_status(500).expect_header("content-type", "application/json");
    assert_eq!(broken.text(), r#"{"error":"internal server error"}"#);
}

#[test]
fn http_errors_give_their_status_and_message() {
    let mut server = server();
    server.get("/todos/7", |_req, _res| Err(HttpError::not_found("no such todo")));
    server.post("/users", |_req, _res| Err(HttpError::conflict(r#"the name "bob" is taken"#)));
    server.get("/busy", |_req, _res| Err(HttpError::new(503, "try again in a minute")));
    let client = TestClient::new(server);

    let missing = client.get("/todos/7").send();
    missing.expect_status(404);
    assert_eq!(missing.text(), r#"{"error":"no such todo"}"#);

    let taken = client.post("/users").send();
    taken.expect_status(409);
    assert_eq!(taken.text(), r#"{"error":"the name \"bob\" is taken"}"#);

    let busy = client.get("/busy").send();
    busy.expect_status(503);
    assert_eq!(busy.text(), r#"{"error":"try again in a minute"}"#);
}

#[test]
fn on_error_builds_the_answer_to_errors_and_panics() {
    let mut server = server();
    server.get("/missing", |_req, _res| Err(HttpError::not_found("no such page")));
    server.get("/io", |_req, res| Ok(res.send_file("/no/such/file")?));
    server.get("/boom", |_req, _res| panic!("boom"));
    server.on_error(|err, req, res| {
        let cause = match err.cause() {
            Some(cause) if cause.is::<std::io::Error>() => "io",
            Some(_) => "other",
            None => "none",
        };
        res.status(err.status()).html(format!("<h1>{}</h1><p>{} {}: {err}</p>", err.message(), cause, req.path));
    });
    let client = TestClient::new(server);

    let missing = client.get("/missing").send();
    missing.expect_status(404).expect_header("content-type", "text/html; charset=utf-8");
    assert_eq!(missing.text(), "<h1>no such page</h1><p>none /missing: no such page</p>");

    let io = client.get("/io").send();
    io.expect_status(500);
    assert!(io.text().starts_with("<h1>internal server error</h1><p>io /io: No such file"), "{}", io.text());

    let boom = client.get("/boom").send();
    boom.expect_status(500);
    assert_eq!(boom.text(), "<h1>internal server error</h1><p>other /boom: panicked: boom</p>");
}

#[test]
fn a_middleware_can_return_an_error_and_outer_middleware_see_the_final_status() {
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&statuses);

    let mut server = server();
    server.use_middleware("/", move |req, res, next| {
        res.set_header("X-Request-Id", "7");
        next.run(req, res);
        log.lock().unwrap().push(res.status_code());
    });
    server.use_middleware("/admin", |req, res, next| {
        if req.header("x-token") != Some("secret") {
            return Err(HttpError::unauthorized("log in first"));
        }
        next.run(req, res);
        Ok(())
    });
    server.get("/admin/stats", |_req, res| res.text("stats"));
    server.get("/broken", |_req, _res| panic!("handler bug"));
    let client = TestClient::new(server);

    let denied = client.get("/admin/stats").send();
    denied.expect_status(401).expect_header("x-request-id", "7");
    assert_eq!(denied.text(), r#"{"error":"log in first"}"#);
    client.get("/admin/stats").header("X-Token", "secret").send().expect_status(200);
    client.get("/broken").send().expect_status(500).expect_header("x-request-id", "7");

    assert_eq!(*statuses.lock().unwrap(), [401, 200, 500]);
}

#[test]
fn a_panic_in_on_error_still_gives_a_500() {
    let mut server = server();
    server.get("/missing", |_req, _res| Err(HttpError::not_found("no such page")));
    server.on_error(|_err, _req, _res| panic!("error handler bug"));
    let client = TestClient::new(server);

    let res = client.get("/missing").send();
    res.expect_status(500);
    assert_eq!(res.text(), r#"{"error":"internal server error"}"#);
}
