use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use rexpress::{
    HttpError, HttpServer,
    json::Value,
    websocket::{Event, Message},
};

const STATIC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/static");
const PAGE: &str = include_str!("../pages/index.html");

const MAX_NAME_LEN: usize = 24;
const MAX_TEXT_LEN: usize = 500;

pub fn app() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7881");
    server.set_static_directory(STATIC_DIR);

    server.get("/", |_req, res| res.html(PAGE));

    server.use_middleware("/chat", |req, res, next| {
        let Some(name) = req.query_param("name").and_then(|name| fits(&name, MAX_NAME_LEN)) else {
            return Err(HttpError::bad_request(format!(
                "give a name of 1 to {MAX_NAME_LEN} characters: /chat?name=Ann"
            )));
        };
        req.locals.insert("name", name);
        next.run(req, res);
        Ok(())
    });

    let online = Arc::new(AtomicUsize::new(0));
    server.register_websocket("/chat", move |ws, event| {
        let name = ws.locals().get::<String>("name").cloned().unwrap_or_default();
        match event {
            Event::Open => {
                let count = online.fetch_add(1, Ordering::Relaxed) + 1;
                ws.send(system(&format!("Welcome, {name}")));
                ws.broadcast(system(&format!("{name} joined")));
                ws.broadcast(presence(count));
            }
            Event::Message(Message::Text(text)) => match fits(&text, MAX_TEXT_LEN) {
                Some(text) => ws.broadcast(chat(&name, &text)),
                None => ws.send(system(&format!("Send text of 1 to {MAX_TEXT_LEN} characters"))),
            },
            Event::Message(Message::Binary(_)) => ws.send(system("Binary messages are not supported")),
            Event::Close => {
                let count = online.fetch_sub(1, Ordering::Relaxed) - 1;
                ws.broadcast(system(&format!("{name} left")));
                ws.broadcast(presence(count));
            }
        }
    });

    server
}

fn fits(text: &str, max: usize) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= max).then(|| text.to_owned())
}

fn chat(name: &str, text: &str) -> String {
    envelope("chat", [("name", Value::String(name.to_owned())), ("text", Value::String(text.to_owned()))])
}

fn system(text: &str) -> String {
    envelope("system", [("text", Value::String(text.to_owned()))])
}

fn presence(count: usize) -> String {
    envelope("online", [("count", Value::Number(count as f64))])
}

fn envelope<const N: usize>(kind: &str, fields: [(&str, Value); N]) -> String {
    let mut object: BTreeMap<String, Value> = fields.into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
    object.insert("type".to_owned(), Value::String(kind.to_owned()));
    Value::Object(object).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_messages_are_trimmed_and_limited() {
        assert_eq!(fits(" Ann ", MAX_NAME_LEN), Some("Ann".to_owned()));
        assert_eq!(fits("   ", MAX_NAME_LEN), None);
        assert_eq!(fits(&"n".repeat(25), MAX_NAME_LEN), None);
        assert_eq!(fits(&"ж".repeat(24), MAX_NAME_LEN), Some("ж".repeat(24)));
        assert_eq!(fits("Hi there", MAX_TEXT_LEN), Some("Hi there".to_owned()));
    }

    #[test]
    fn envelopes_are_json() {
        assert_eq!(chat("Ann", "a \"quote\""), r#"{"name":"Ann","text":"a \"quote\"","type":"chat"}"#);
        assert_eq!(presence(3), r#"{"count":3,"type":"online"}"#);
    }
}
