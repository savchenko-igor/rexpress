use rexpress::testing::{TestClient, TestResponse};
use websocket_chat::app;

fn handshake(client: &TestClient, target: &str) -> TestResponse {
    client
        .get(target)
        .header("Upgrade", "websocket")
        .header("Connection", "Upgrade")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
}

#[test]
fn the_chat_page_and_its_style_are_served() {
    let client = TestClient::new(app());

    let page = client.get("/").send();
    page.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    assert!(page.text().contains("/chat?name="), "the page connects to /chat with a name");

    client
        .get("/static/style.css")
        .send()
        .expect_status(200)
        .expect_header("content-type", "text/css; charset=utf-8");
}

#[test]
fn the_chat_opens_for_a_name() {
    let client = TestClient::new(app());

    handshake(&client, "/chat?name=Ann")
        .expect_status(101)
        .expect_header("upgrade", "websocket")
        .expect_header("sec-websocket-accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");

    let long_cyrillic = format!("/chat?name={}", "%D0%96".repeat(24));
    handshake(&client, &long_cyrillic).expect_status(101);
}

#[test]
fn the_chat_does_not_open_without_a_name_or_with_a_long_one() {
    let client = TestClient::new(app());
    let too_long = format!("/chat?name={}", "n".repeat(25));

    for target in ["/chat", "/chat?name=", "/chat?name=%20%20", too_long.as_str()] {
        let res = handshake(&client, target);
        res.expect_status(400);
        let error = res.json().get("error").and_then(|v| v.as_str()).map(str::to_owned);
        assert_eq!(error.as_deref(), Some("give a name of 1 to 24 characters: /chat?name=Ann"), "{target}");
    }
}

#[test]
fn plain_requests_to_the_chat_are_refused() {
    let client = TestClient::new(app());
    client.get("/chat?name=Ann").send().expect_status(426);
    client.post("/chat?name=Ann").send().expect_status(405).expect_header("allow", "GET, OPTIONS");
}
