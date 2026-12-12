use std::sync::{Arc, Mutex};

use rexpress::{HttpServer, testing::TestClient};

fn server() -> HttpServer {
    HttpServer::new("127.0.0.1:0")
}

#[test]
fn a_parameter_takes_one_segment() {
    let mut server = server();
    server.get("/users/:id", |req, res| res.text(format!("user {}", req.params["id"])));
    server.get("/users/:user/posts/:post", |req, res| {
        res.text(format!("post {} of user {}", req.params["post"], req.params["user"]));
    });
    let client = TestClient::new(server);

    assert_eq!(client.get("/users/7").send().text(), "user 7");
    assert_eq!(client.get("/users/7/").send().text(), "user 7");
    assert_eq!(client.get("/users/7/posts/12").send().text(), "post 12 of user 7");
    client.get("/users").send().expect_status(404);
    client.get("/users/7/posts").send().expect_status(404);
}

#[test]
fn values_are_decoded() {
    let mut server = server();
    server.get("/tags/:tag", |req, res| res.text(req.params["tag"].to_owned()));
    let client = TestClient::new(server);

    assert_eq!(client.get("/tags/caf%C3%A9").send().text(), "café");
    assert_eq!(client.get("/tags/a%20b").send().text(), "a b");
    client.get("/tags/a%2Fb").send().expect_status(400);
}

#[test]
fn a_wildcard_takes_the_rest_of_the_path() {
    let mut server = server();
    server.get("/files/*path", |req, res| res.text(req.params["path"].to_owned()));
    let client = TestClient::new(server);

    assert_eq!(client.get("/files/docs/a%20b/c.txt").send().text(), "docs/a b/c.txt");
    assert_eq!(client.get("/files/docs/").send().text(), "docs");
    client.get("/files").send().expect_status(404);
}

#[test]
fn a_fixed_path_wins_over_a_parameter_whatever_the_order() {
    let mut server = server();
    server.get("/users/:id", |req, res| res.text(format!("user {}", req.params["id"])));
    server.get("/users/me", |_req, res| res.text("me"));
    let client = TestClient::new(server);

    assert_eq!(client.get("/users/me").send().text(), "me");
    assert_eq!(client.get("/users/7").send().text(), "user 7");
}

#[test]
fn a_route_without_the_method_leaves_the_request_to_the_next_route() {
    let mut server = server();
    server.get("/users/me", |_req, res| res.text("me"));
    server.delete("/users/:id", |req, res| res.text(format!("deleted {}", req.params["id"])));
    let client = TestClient::new(server);

    assert_eq!(client.delete("/users/me").send().text(), "deleted me");
    client.post("/users/me").send().expect_status(405).expect_header("allow", "DELETE, GET, HEAD, OPTIONS");
    client.options("/users/me").send().expect_status(204).expect_header("allow", "DELETE, GET, HEAD, OPTIONS");
    client.options("/users/7").send().expect_status(204).expect_header("allow", "DELETE, OPTIONS");
}

#[test]
fn route_head_and_all_work_with_patterns() {
    let mut server = server();
    server
        .route("/todos/:id")
        .get(|req, res| res.text(format!("get {}", req.params["id"])))
        .put(|req, res| res.text(format!("put {}", req.params["id"])));
    server.all("/api/*rest", |req, res| res.text(format!("{} {}", req.method, req.params["rest"])));
    server.get("/api/status", |_req, res| res.text("ok"));
    let client = TestClient::new(server);

    assert_eq!(client.put("/todos/3").send().text(), "put 3");
    let head = client.head("/todos/3").send();
    head.expect_status(200);
    assert!(head.body().is_empty());
    client.patch("/todos/3").send().expect_status(405).expect_header("allow", "GET, HEAD, OPTIONS, PUT");

    assert_eq!(client.get("/api/status").send().text(), "ok");
    assert_eq!(client.post("/api/status").send().text(), "POST status");
    assert_eq!(client.get("/api/v2/items").send().text(), "GET v2/items");
}

#[test]
fn options_star_lists_the_methods_of_all_routes() {
    let mut server = server();
    server.get("/a", |_req, _res| {});
    server.delete("/b/:id", |_req, _res| {});
    server.register_handler("PURGE", "/cache/*key", |_req, _res| {});
    let client = TestClient::new(server);

    client
        .request("OPTIONS", "*")
        .send()
        .expect_status(204)
        .expect_header("allow", "DELETE, GET, HEAD, OPTIONS, PURGE");
}

#[test]
fn middleware_runs_before_routing_and_sees_no_params() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);

    let mut server = server();
    server.use_middleware("/users", move |req, res, next| {
        log.lock().unwrap().push(req.params.get("id").map(str::to_owned));
        next.run(req, res);
    });
    server.get("/users/:id", |req, res| res.text(req.params["id"].to_owned()));
    let client = TestClient::new(server);

    assert_eq!(client.get("/users/7").send().text(), "7");
    assert_eq!(*seen.lock().unwrap(), [None]);
}

#[test]
fn a_parameter_name_the_route_lacks_gives_500() {
    let mut server = server();
    server.get("/users/:id", |req, res| res.text(req.params["user_id"].to_owned()));
    server.on_error(|err, _req, res| res.status(err.status()).text(err.to_string()));
    let client = TestClient::new(server);

    let res = client.get("/users/7").send();
    res.expect_status(500);
    assert_eq!(res.text(), r#"panicked: no route parameter "user_id"; the route has ["id"]"#);
}

#[test]
#[should_panic(expected = r#"invalid route "/users/:id?": ":id?" is not a parameter"#)]
fn a_malformed_route_panics_when_it_is_added() {
    server().get("/users/:id?", |_req, _res| {});
}
