use std::sync::atomic::{AtomicU64, Ordering};

use rexpress::{HttpServer, testing::TestClient};

struct User {
    login: String,
}

struct Hits(AtomicU64);

fn app() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.set_state(Hits(AtomicU64::new(0)));

    server.use_middleware("/", |req, res, next| {
        next.run(req, res);
        if let Some(user) = req.locals.get::<User>("user") {
            res.set_header("X-User", user.login.as_str());
        }
    });
    server.use_middleware("/account", |req, res, next| {
        let hits = req.state::<Hits>().0.fetch_add(1, Ordering::Relaxed) + 1;
        req.locals.insert("user", User { login: "alice".to_owned() });
        req.locals.insert("hits", hits);
        next.run(req, res);
    });

    server.get("/account", |req, res| {
        let login = req.locals.get::<User>("user").map_or("", |user| user.login.as_str());
        let hits = req.locals.get::<u64>("hits").copied().unwrap_or_default();
        res.text(format!("{login} {hits}"));
    });
    server.get("/wrong-type", |req, res| {
        req.locals.insert("count", 1_u32);
        res.text(req.locals.get::<String>("count").cloned().unwrap_or_default());
    });
    server.get("/missing-state", |req, res| res.text(req.state::<String>().as_str()));
    server
}

#[test]
fn locals_go_from_middleware_to_the_handler_and_back_out() {
    let client = TestClient::new(app());
    let res = client.get("/account").send();
    res.expect_status(200).expect_header("x-user", "alice");
    assert_eq!(res.text(), "alice 1");
    assert_eq!(client.get("/account").send().text(), "alice 2", "the state is shared by the requests");

    let other = client.get("/other").send();
    assert_eq!((other.status(), other.header("x-user")), (404, None), "each request has its own locals");
}

#[test]
fn a_value_of_another_type_or_a_missing_state_is_a_500() {
    let client = TestClient::new(app());
    client.get("/wrong-type").send().expect_status(500);
    client.get("/missing-state").send().expect_status(500);
}
