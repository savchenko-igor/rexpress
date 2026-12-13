# rexpress

A lightweight multithreaded HTTP/1.1 and WebSocket server for Rust in the Express style, built on
[mio](https://crates.io/crates/mio). Routes, middleware, sessions, templates, static files and
uploads read the way they do in Express, and an HTTP client and a test client come with it.

```toml
[dependencies]
rexpress = "0.6"
```

```rust no_run
use rexpress::HttpServer;

fn main() {
    let mut server = HttpServer::new("127.0.0.1:8080");
    server.set_workers(HttpServer::available_cores());
    server.get("/", |_req, res| res.text("Hello, world!"));
    server.handle_incoming_connections();
}
```

**[Documentation](https://github.com/savchenko-igor/rexpress/blob/main/docs/README.md)**: routing,
middleware, sessions, templates, WebSocket, uploads, the HTTP client, testing, and a comparison
with Express in every section.

**[Examples](https://github.com/savchenko-igor/rexpress/tree/main/examples)**: eleven apps to run
and read, from a JSON API to React rendered on the server.

Runs on Linux and macOS. License: MIT OR Apache-2.0, at your option.
