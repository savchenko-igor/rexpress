use rexpress::{HttpServer, SameSite, testing::TestClient};

fn server() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:0");
    server.post("/login", |req, res| {
        let name = req.body_str().into_owned();
        res.cookie("user", &name).max_age(3600);
        res.cookie("prefs", "compact").path("/settings").http_only().same_site(SameSite::Strict);
    });
    server.get("/user", |req, res| res.text(req.cookie("user").unwrap_or("-").to_owned()));
    server.post("/logout", |_req, res| {
        res.clear_cookie("user");
    });
    server.get("/bad-name", |_req, res| {
        res.cookie("user name", "alice");
    });
    server
}

#[test]
fn a_cookie_comes_back_to_the_app_decoded() {
    let client = TestClient::new(server());
    let browser = client.agent();

    let login = browser.post("/login").body("Ann Smith; Ж").send();
    let set_cookies: Vec<&str> =
        login.headers().filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie")).map(|(_, value)| value).collect();
    assert_eq!(
        set_cookies,
        ["user=Ann%20Smith%3B%20%D0%96; Path=/; Max-Age=3600", "prefs=compact; Path=/settings; HttpOnly; SameSite=Strict"]
    );
    assert_eq!(browser.get("/user").send().text(), "Ann Smith; Ж");

    browser.post("/logout").send().expect_header("set-cookie", "user=; Path=/; Max-Age=0");
    assert_eq!(browser.cookie("user"), None);
    assert_eq!(browser.get("/user").send().text(), "-");
}

#[test]
fn cookies_from_the_client_are_decoded_like_cookie_parser_does() {
    let client = TestClient::new(server());
    let user = |cookie: &str| client.get("/user").header("Cookie", cookie).send().text().into_owned();
    assert_eq!(user("user=%D0%96"), "Ж");
    assert_eq!(user(r#"user="quoted""#), "quoted");
    assert_eq!(user("user=a+b"), "a+b", "+ is not a space in a cookie");
    assert_eq!(user("user=100%"), "100%", "a malformed escape stays as it came");
    assert_eq!(user("theme=dark; user=bob; user=eve"), "bob", "the first of two");
}

#[test]
fn a_cookie_name_with_a_space_is_a_500() {
    TestClient::new(server()).get("/bad-name").send().expect_status(500);
}
