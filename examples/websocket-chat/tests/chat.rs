use rexpress::testing::TestClient;
use websocket_chat::app;

#[test]
fn the_chat_page_and_its_style_are_served() {
    let client = TestClient::new(app());

    let page = client.get("/").send();
    page.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    assert!(page.text().contains("/chat"), "the page connects to /chat");

    client
        .get("/static/style.css")
        .send()
        .expect_status(200)
        .expect_header("content-type", "text/css; charset=utf-8");
}

#[test]
fn the_chat_accepts_a_websocket_handshake() {
    let res = TestClient::new(app())
        .get("/chat")
        .header("Upgrade", "websocket")
        .header("Connection", "Upgrade")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send();

    res.expect_status(101)
        .expect_header("upgrade", "websocket")
        .expect_header("sec-websocket-accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
}

#[test]
fn plain_requests_to_the_chat_are_refused() {
    let client = TestClient::new(app());
    client.get("/chat").send().expect_status(426);
    client.post("/chat").send().expect_status(405).expect_header("allow", "GET, OPTIONS");
}
