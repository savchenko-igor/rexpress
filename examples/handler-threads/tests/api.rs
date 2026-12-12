use std::{
    thread,
    time::{Duration, Instant},
};

use handler_threads::{Db, User, app};
use rexpress::testing::TestClient;

fn client() -> TestClient {
    TestClient::new(app(Db::new(2, Duration::from_millis(5))))
}

#[test]
fn a_user_comes_from_the_database() {
    let client = client();
    let started = Instant::now();
    let res = client.get("/users/2").send();
    res.expect_status(200).expect_header("content-type", "application/json");
    assert_eq!(res.json_as::<User>(), User { id: 2, name: "bob".into() });
    assert!(started.elapsed() >= Duration::from_millis(5), "a query takes 5 ms");
}

#[test]
fn an_unknown_user_is_404() {
    let client = client();
    for path in ["/users/99", "/users/abc"] {
        let res = client.get(path).send();
        res.expect_status(404);
        assert_eq!(res.text(), r#"{"error":"no such user"}"#, "{path}");
    }
}

#[test]
fn health_needs_no_database() {
    let res = client().get("/health").send();
    res.expect_status(200);
    assert_eq!(res.json().get("status").and_then(|v| v.as_str()), Some("ok"));
}

#[test]
fn a_query_waits_for_a_free_connection() {
    let db = Db::new(1, Duration::from_millis(5));
    let taken = db.get().unwrap();
    thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let started = Instant::now();
            db.get().unwrap().find_user(1).unwrap();
            started.elapsed()
        });
        thread::sleep(Duration::from_millis(50));
        drop(taken);
        assert!(waiting.join().unwrap() >= Duration::from_millis(50), "it waited for the connection");
    });
}
