use std::{
    panic,
    sync::{Arc, Mutex},
};

use rexpress::{HttpError, HttpServer, Next, Request, Response, Router, testing::TestClient};

fn echo(req: &mut Request, res: &mut Response) {
    let mut text = req.path.clone();
    for (name, value) in req.params.iter() {
        text += &format!(" {name}={value}");
    }
    res.text(text);
}

fn require_user(req: &mut Request, res: &mut Response, next: Next<'_>) -> rexpress::Result {
    let user = req.header("x-user").ok_or_else(|| HttpError::unauthorized("log in first"))?.to_owned();
    req.locals.insert("user", user);
    next.run(req, res);
    Ok(())
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<&'static str>>>);

impl Log {
    fn middleware(&self, name: &'static str) -> impl Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static {
        let log = self.clone();
        move |req, res, next| {
            log.0.lock().unwrap().push(name);
            next.run(req, res);
        }
    }

    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

#[test]
fn a_router_answers_under_the_prefix_of_mount() {
    let mut todos = Router::new();
    todos.get("/", echo).post("/", echo);
    todos.route("/:id").get(echo).delete(echo);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.mount("/todos", todos);
    let client = TestClient::new(server);

    assert_eq!(client.get("/todos").send().text(), "/todos");
    assert_eq!(client.get("/todos/").send().text(), "/todos/");
    assert_eq!(client.post("/todos").send().text(), "/todos");
    assert_eq!(client.get("/todos/7").send().text(), "/todos/7 id=7", "req.path is the whole path");
    client.delete("/todos/7").send().expect_status(200);
    client.put("/todos/7").send().expect_status(405).expect_header("allow", "DELETE, GET, HEAD, OPTIONS");
    client.get("/7").send().expect_status(404);
}

#[test]
fn routers_mount_routers_and_params_of_every_prefix_reach_the_handler() {
    let mut posts = Router::new();
    posts.get("/", echo).get("/:id", echo);
    let mut users = Router::new();
    users.get("/:user", echo);
    users.mount("/:user/posts", posts);
    let mut api = Router::new();
    api.mount("/users", users);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.mount("/api/v1/", api);
    let client = TestClient::new(server);

    assert_eq!(client.get("/api/v1/users/7").send().text(), "/api/v1/users/7 user=7");
    assert_eq!(client.get("/api/v1/users/7/posts").send().text(), "/api/v1/users/7/posts user=7");
    assert_eq!(client.get("/api/v1/users/7/posts/3").send().text(), "/api/v1/users/7/posts/3 user=7 id=3");
}

#[test]
fn router_middleware_runs_for_its_prefix_in_the_order_of_mount() {
    let log = Log::default();
    let mut admin = Router::new();
    admin.use_middleware("/", log.middleware("admin"));
    admin.use_middleware("/reports", log.middleware("reports"));
    admin.get("/", echo).get("/reports", echo);

    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", log.middleware("before"));
    server.mount("/admin", admin);
    server.use_middleware("/", log.middleware("after"));
    server.get("/administrator", echo);
    let client = TestClient::new(server);

    client.get("/admin").send().expect_status(200);
    assert_eq!(log.take(), ["before", "admin", "after"]);
    client.get("/admin/reports").send().expect_status(200);
    assert_eq!(log.take(), ["before", "admin", "reports", "after"]);
    client.get("/admin/missing").send().expect_status(404);
    assert_eq!(log.take(), ["before", "admin", "after"], "a path with no route is under the prefix too");
    client.get("/administrator").send().expect_status(200);
    assert_eq!(log.take(), ["before", "after"]);
}

#[test]
fn route_middleware_runs_before_the_handlers_added_after_it() {
    let log = Log::default();
    let mut server = HttpServer::new("127.0.0.1:0");
    server.use_middleware("/", log.middleware("app"));
    server
        .route("/reports/:id")
        .get(echo)
        .with(log.middleware("first"))
        .with(require_user)
        .put(|req, res| {
            let user = req.locals.get::<String>("user").unwrap();
            res.text(format!("{user} saved {}", req.params["id"]));
        });
    server.get("/open", echo);
    let client = TestClient::new(server);

    client.get("/reports/7").send().expect_status(200);
    assert_eq!(log.take(), ["app"], "get came before with");

    client.put("/reports/7").send().expect_status(401).expect_header("content-type", "application/json");
    assert_eq!(log.take(), ["app", "first"]);
    assert_eq!(client.put("/reports/7").header("X-User", "ann").send().text(), "ann saved 7");
    assert_eq!(log.take(), ["app", "first"]);

    client.get("/open").send().expect_status(200);
    assert_eq!(log.take(), ["app"]);
}

#[test]
fn a_method_without_a_shorthand_gets_the_middleware_and_the_body_limit_of_its_route() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server
        .route("/files/:name")
        .with(require_user)
        .max_body_size(8)
        .get(echo)
        .method("PROPFIND", |req, res| {
            let user = req.locals.get::<String>("user").unwrap();
            res.status(207).text(format!("{user} asked for {}", req.params["name"]));
        });
    let client = TestClient::new(server);

    client.request("PROPFIND", "/files/a.txt").send().expect_status(401);
    let found = client.request("PROPFIND", "/files/a.txt").header("X-User", "ann").send();
    found.expect_status(207);
    assert_eq!(found.text(), "ann asked for a.txt");
    client.request("PROPFIND", "/files/a.txt").header("X-User", "ann").body("123456789").send().expect_status(413);
    client.options("/files/a.txt").send().expect_header("allow", "GET, HEAD, OPTIONS, PROPFIND");
    client.request("MKCOL", "/files/a.txt").send().expect_status(405);
}

#[test]
fn head_runs_the_middleware_of_get_and_404_405_and_options_do_not_reach_it() {
    let log = Log::default();
    let mut server = HttpServer::new("127.0.0.1:0");
    server.route("/private").with(log.middleware("private")).with(require_user).get(echo);
    let client = TestClient::new(server);

    client.head("/private").send().expect_status(401);
    client.get("/private").header("X-User", "ann").send().expect_status(200);
    assert_eq!(log.take(), ["private", "private"]);

    client.post("/private").send().expect_status(405);
    client.options("/private").send().expect_status(204).expect_header("allow", "GET, HEAD, OPTIONS");
    client.get("/private/more").send().expect_status(404);
    assert!(log.take().is_empty());
}

#[test]
fn route_middleware_sees_the_params_and_its_errors_and_panics_are_answered() {
    let mut server = HttpServer::new("127.0.0.1:0");
    server
        .route("/items/:id")
        .with(|req: &mut Request, res: &mut Response, next: Next<'_>| match req.params["id"].as_str() {
            "0" => Err(HttpError::not_found("no item 0")),
            "bug" => panic!("middleware bug"),
            _ => {
                next.run(req, res);
                Ok(())
            }
        })
        .get(echo);
    let client = TestClient::new(server);

    assert_eq!(client.get("/items/1").send().text(), "/items/1 id=1");
    let missing = client.get("/items/0").send();
    missing.expect_status(404);
    assert_eq!(missing.text(), r#"{"error":"no item 0"}"#);
    client.get("/items/bug").send().expect_status(500);
}

#[test]
fn a_route_of_a_router_keeps_its_middleware() {
    let mut admin = Router::new();
    admin.route("/").with(require_user).get(echo);
    admin.get("/login", echo);
    let mut server = HttpServer::new("127.0.0.1:0");
    server.mount("/admin", admin);
    let client = TestClient::new(server);

    client.get("/admin").send().expect_status(401);
    client.get("/admin").header("X-User", "ann").send().expect_status(200);
    client.get("/admin/login").send().expect_status(200);
}

fn panic_message(f: impl FnOnce()) -> String {
    let payload = panic::catch_unwind(panic::AssertUnwindSafe(f)).expect_err("no panic");
    payload.downcast_ref::<String>().cloned().unwrap_or_default()
}

#[test]
fn mistakes_in_routers_panic_where_they_are_made() {
    assert_eq!(
        panic_message(|| _ = Router::new().get("users", echo)),
        r#"invalid route "users": a route starts with '/'"#
    );
    assert_eq!(
        panic_message(|| HttpServer::new("127.0.0.1:0").mount("todos", Router::new())),
        r#"mount: invalid prefix "todos": a route starts with '/'"#
    );
    assert_eq!(
        panic_message(|| HttpServer::new("127.0.0.1:0").mount("/files/*path", Router::new())),
        r#"mount: the prefix "/files/*path" ends with the wildcard "*path", so no path can go after it"#
    );

    let mut by_id = Router::new();
    by_id.get("/:id", echo);
    assert_eq!(
        panic_message(|| HttpServer::new("127.0.0.1:0").mount("/users/:id", by_id)),
        r#"invalid route "/users/:id/:id": the name "id" is used twice"#
    );

    let mut with_middleware = Router::new();
    with_middleware.use_middleware("/", |req: &mut Request, res: &mut Response, next: Next<'_>| next.run(req, res));
    let message = panic_message(|| Router::new().mount("/users/:user", with_middleware));
    assert!(message.starts_with(r#"mount("/users/:user"): a middleware prefix is fixed text"#), "{message}");
}
