use rexpress::{HttpError, HttpServer};
use serde::Serialize;

const PUBLIC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/public");
const ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/public/assets");

#[derive(Serialize)]
struct Note {
    id: u32,
    title: &'static str,
    text: &'static str,
}

const NOTES: [Note; 3] = [
    Note { id: 1, title: "Links", text: "A link changes the address with pushState, and app.js draws the page." },
    Note { id: 2, title: "Reload", text: "A reload asks the server for /notes/2, and the fallback sends index.html." },
    Note { id: 3, title: "Assets", text: "The browser keeps the files of /assets for an hour." },
];

pub fn app() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7885");
    server.get("/api/notes", |_req, res| res.json(&NOTES));
    server.get("/api/notes/:id", |req, res| {
        let note = NOTES.iter().find(|note| note.id.to_string() == req.params["id"]);
        res.json(note.ok_or_else(|| HttpError::not_found("no such note"))?);
        Ok(())
    });
    server.serve_static("/assets", ASSETS_DIR).max_age(60 * 60);
    server.serve_static("/", PUBLIC_DIR).fallback("index.html");
    server
}
