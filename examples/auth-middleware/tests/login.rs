use auth_middleware::app;
use rexpress::testing::{TestAgent, TestClient};

fn logged_in(client: &TestClient) -> TestAgent<'_> {
    let browser = client.agent();
    browser
        .post("/account/login")
        .form([("login", "alice"), ("password", "wonderland")])
        .send()
        .expect_status(303)
        .expect_header("location", "/account/index");
    browser
}

#[test]
fn the_home_page_needs_no_login() {
    let res = TestClient::new(app()).get("/").send();
    res.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
}

#[test]
fn account_pages_send_a_visitor_to_the_login_form() {
    let client = TestClient::new(app());

    client
        .get("/account/index")
        .send()
        .expect_status(303)
        .expect_header("location", "/account/login?next=/account/index");

    let form = client.get("/account/login?next=/account/index").send();
    form.expect_status(200);
    assert!(form.text().contains(r#"<input type="hidden" name="next" value="/account/index">"#));
}

#[test]
fn account_moved_for_good_to_the_account_page() {
    let res = TestClient::new(app()).get("/account").send();
    res.expect_status(301).expect_header("location", "/account/index");
    assert!(res.body().is_empty());
}

#[test]
fn the_account_api_without_a_login_is_401() {
    let res = TestClient::new(app()).post("/account/changeName").json_text(r#"{"name":"Eve"}"#).send();
    res.expect_status(401);
    assert_eq!(res.text(), r#"{"error":"log in first"}"#);
}

#[test]
fn a_wrong_password_shows_the_form_again() {
    let res = TestClient::new(app())
        .post("/account/login")
        .form([("login", "alice"), ("password", "builder")])
        .send();
    res.expect_status(401);
    assert!(res.text().contains(r#"<p class="error" role="alert">Wrong login or password</p>"#));
    assert_eq!(res.cookie("SID"), None);
}

#[test]
fn after_login_the_account_page_opens() {
    let client = TestClient::new(app());
    let browser = logged_in(&client);

    let page = browser.get("/account/index").send();
    page.expect_status(200);
    assert!(page.text().contains(r#"<span id="greeting">Alice</span>"#));

    browser.get("/account/login").send().expect_status(303).expect_header("location", "/account/index");
}

#[test]
fn login_returns_to_the_page_asked_for_but_never_to_another_site() {
    let client = TestClient::new(app());
    let log_in = |next: &str| {
        let form = [("login", "bob"), ("password", "builder"), ("next", next)];
        client.agent().post("/account/login").form(form).send()
    };

    log_in("/account").expect_status(303).expect_header("location", "/account");
    log_in("//evil.example").expect_status(303).expect_header("location", "/account/index");
    log_in("https://evil.example").expect_status(303).expect_header("location", "/account/index");
}

#[test]
fn the_name_changes_over_json() {
    let client = TestClient::new(app());
    let browser = logged_in(&client);

    let res = browser.post("/account/changeName").json_text(r#"{"name":"Queen Alice"}"#).send();
    res.expect_status(200);
    assert_eq!(res.text(), r#"{"login":"alice","name":"Queen Alice"}"#);
    assert!(browser.get("/account/index").send().text().contains("Queen Alice"));

    browser.post("/account/changeName").json_text("not json").send().expect_status(400);
    let too_long = format!(r#"{{"name":"{}"}}"#, "x".repeat(41));
    browser.post("/account/changeName").json_text(too_long).send().expect_status(400);
}

#[test]
fn a_name_with_markup_is_escaped_on_the_page() {
    let client = TestClient::new(app());
    let browser = logged_in(&client);

    browser
        .post("/account/changeName")
        .json_text(r#"{"name":"<script>alert(1)</script>"}"#)
        .send()
        .expect_status(200);

    let page = browser.get("/account/index").send().text().into_owned();
    assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!page.contains("<script>alert(1)"));
}

#[test]
fn logout_ends_the_session() {
    let client = TestClient::new(app());
    let browser = logged_in(&client);

    browser.post("/account/logout").send().expect_status(303).expect_header("location", "/");
    assert_eq!(browser.cookie("SID"), None);
    browser.get("/account/index").send().expect_status(303);
}

#[test]
fn the_login_form_takes_five_tries_a_minute() {
    let client = TestClient::new(app());
    let wrong_password = || client.post("/account/login").form([("login", "alice"), ("password", "builder")]).send();
    for _ in 0..5 {
        wrong_password().expect_status(401);
    }
    wrong_password().expect_status(429).expect_header("retry-after", "60");
    client.get("/account/login").send().expect_status(200);
}

#[test]
fn pages_have_the_security_headers() {
    TestClient::new(app())
        .get("/")
        .send()
        .expect_header("x-content-type-options", "nosniff")
        .expect_header("x-frame-options", "SAMEORIGIN")
        .expect_header("referrer-policy", "no-referrer");
}
