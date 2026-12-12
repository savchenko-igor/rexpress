use react_ssr::{app, frontend_is_built, init_v8_for_tests};
use rexpress::testing::TestClient;

fn client() -> Option<TestClient> {
    if !frontend_is_built() {
        eprintln!("skipped: the frontend is not built (cd examples/react-ssr && npm install && npm run build)");
        return None;
    }
    init_v8_for_tests();
    Some(TestClient::new(app()))
}

#[test]
fn the_page_is_rendered_on_the_server() {
    let Some(client) = client() else { return };

    let res = client.get("/").send();
    res.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    let timing = res.header("server-timing").unwrap_or_default();
    assert!(!timing.contains("ssr-failed"), "server-timing: {timing}");

    let html = res.text();
    assert!(html.contains("<h1>React on a Rust server</h1>"), "React rendered the page in V8");
    assert!(html.contains(r#""rendering":"ssr""#));
}

#[test]
fn visits_are_counted_in_the_session() {
    let Some(client) = client() else { return };
    let browser = client.agent();

    assert!(browser.get("/").send().text().contains(r#""visits":1"#));
    assert!(browser.get("/").send().text().contains(r#""visits":2"#));
    assert!(client.agent().get("/").send().text().contains(r#""visits":1"#), "another browser starts at 1");
}

#[test]
fn the_client_bundle_and_style_are_served() {
    let Some(client) = client() else { return };

    let page = client.get("/").send().text().into_owned();
    assert!(page.contains(r#"<script src="/static/assets/client.js""#));

    client
        .get("/static/assets/client.js")
        .send()
        .expect_status(200)
        .expect_header("content-type", "text/javascript; charset=utf-8");
    client
        .get("/static/style.css")
        .send()
        .expect_status(200)
        .expect_header("content-type", "text/css; charset=utf-8");
}
