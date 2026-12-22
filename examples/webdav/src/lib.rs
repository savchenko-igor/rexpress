mod dav;
mod locks;
mod props;
mod xml;

use std::path::PathBuf;

use rexpress::{
    HttpServer, Request, Response,
    middleware::{DigestAuth, digest_auth, logger},
};

pub use dav::{Drive, webdav};

pub const PREFIX: &str = "/webdav";

const HOME: &str = r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>WebDAV</title></head>
<body>
<h1>A folder as a network drive</h1>
<p>macOS Finder: Go → Connect to Server → <code>http://127.0.0.1:7887/webdav/</code></p>
<p>Windows: Map network drive → <code>http://127.0.0.1:7887/webdav/</code>,
or <code>net use * http://127.0.0.1:7887/webdav/</code></p>
<p>Linux: <code>webdav://127.0.0.1:7887/webdav/</code> in Dolphin,
or <code>gio mount dav://127.0.0.1:7887/webdav/</code>, or the same address in Files → Other Locations</p>
<p>In a browser: <a href="/webdav/">/webdav/</a></p>
</body>
</html>
"#;

pub fn app(root: impl Into<PathBuf>, user: &str, password: &str) -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7887");
    let drive = webdav(PREFIX, root);

    server.use_middleware("/", logger());
    server.get("/", home);
    server.use_middleware(PREFIX, digest_auth(DigestAuth::new("WebDAV").user(user, password)));
    server.handle_requests(PREFIX, drive.uploads());
    server.use_middleware(PREFIX, drive.requests());

    server
}

fn home(_req: &mut Request, res: &mut Response) {
    res.html(HOME);
}
