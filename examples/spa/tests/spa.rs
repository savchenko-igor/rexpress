use rexpress::testing::TestClient;
use serde::Deserialize;
use spa::app;

const PAGE: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

#[derive(Deserialize, Debug, PartialEq)]
struct Note {
    id: u32,
    title: String,
}

#[test]
fn every_page_of_the_app_is_index_html() {
    let client = TestClient::new(app());
    let home = client.get("/").header("Accept", PAGE).send();
    home.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    home.expect_header("cache-control", "no-cache");
    assert!(home.text().contains(r#"<script type="module" src="/assets/app.js">"#));

    for path in ["/notes/2", "/about", "/no/such/page"] {
        let page = client.get(path).header("Accept", PAGE).send();
        page.expect_status(200);
        assert_eq!(page.text(), home.text(), "{path}");
    }
}

#[test]
fn assets_are_kept_for_an_hour() {
    let client = TestClient::new(app());
    let js = client.get("/assets/app.js").send();
    js.expect_status(200).expect_header("content-type", "text/javascript; charset=utf-8");
    js.expect_header("cache-control", "public, max-age=3600");
    client.get("/assets/style.css").send().expect_header("cache-control", "public, max-age=3600");
    client.get("/assets/missing.js").header("Accept", PAGE).send().expect_status(404);
    client.get("/missing.png").header("Accept", PAGE).send().expect_status(404);
}

#[test]
fn the_api_answers_with_json_and_not_with_the_page() {
    let client = TestClient::new(app());
    let notes: Vec<Note> = client.get("/api/notes").header("Accept", PAGE).send().json_as();
    assert_eq!(notes.len(), 3);
    assert_eq!(notes[1], Note { id: 2, title: "Reload".into() });

    let note: Note = client.get("/api/notes/3").send().json_as();
    assert_eq!(note.title, "Assets");
    client.get("/api/notes/9").send().expect_status(404).expect_header("content-type", "application/json");
    client.get("/notes/2").header("Accept", "application/json").send().expect_status(404);
}
