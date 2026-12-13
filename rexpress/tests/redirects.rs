use rexpress::{HttpServer, testing::TestClient};

fn client() -> TestClient {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.post("/todos", |_req, res| {
        res.html("<p>saved</p>");
        res.redirect("/todos");
    });
    server.get("/old", |_req, res| res.redirect_with(301, "/new"));
    server.get("/moved/:status", |req, res| {
        let status = req.params["status"].parse().unwrap_or(0);
        res.redirect_with(status, "/new");
    });
    server.on_error(|err, _req, res| res.status(err.status()).text(err.to_string()));
    TestClient::new(server)
}

#[test]
fn redirect_sends_303_with_the_location_and_no_body() {
    let res = client().post("/todos").form([("title", "Buy milk")]).send();
    res.expect_status(303).expect_header("location", "/todos");
    assert_eq!(res.header("content-type"), None);
    assert!(res.body().is_empty());
}

#[test]
fn redirect_with_sends_the_status_given() {
    let client = client();
    let res = client.get("/old").send();
    res.expect_status(301).expect_header("location", "/new");
    assert!(res.body().is_empty());

    for status in [302, 303, 307, 308] {
        client.get(&format!("/moved/{status}")).send().expect_status(status).expect_header("location", "/new");
    }
}

#[test]
fn redirect_with_a_status_that_is_not_a_redirect_is_a_500() {
    let client = client();
    for status in [200, 304, 404] {
        let res = client.get(&format!("/moved/{status}")).send();
        res.expect_status(500);
        let message = format!("panicked: res.redirect_with: {status} is not a redirect; use 301, 302, 303, 307 or 308");
        assert_eq!(res.text(), message);
        assert_eq!(res.header("location"), None);
    }
}
