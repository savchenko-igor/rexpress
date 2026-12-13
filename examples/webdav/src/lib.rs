mod dav;
mod locks;
mod props;
mod xml;

use std::path::PathBuf;

use rexpress::{
    HttpServer, Request, Response,
    middleware::{BasicAuth, basic_auth, logger},
};

pub use dav::webdav;

pub const PREFIX: &str = "/webdav";
pub const MAX_FILE: usize = 100 * 1024 * 1024;

const HOME: &str = r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>WebDAV</title></head>
<body>
<h1>A folder as a network drive</h1>
<p>macOS Finder: Go → Connect to Server → <code>http://127.0.0.1:7887/webdav/</code></p>
<p>Linux: <code>gio mount dav://127.0.0.1:7887/webdav/</code>, or the same address in Files → Other Locations</p>
<p>In a browser: <a href="/webdav/">/webdav/</a></p>
</body>
</html>
"#;

pub fn app(root: impl Into<PathBuf>, user: &str, password: &str) -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7887");
    server.set_max_body_size(MAX_FILE);
    server.set_request_timeout(300);

    server.use_middleware("/", logger());
    server.get("/", home);
    server.use_middleware(PREFIX, basic_auth(BasicAuth::new("WebDAV").user(user, password)));
    server.use_middleware(PREFIX, webdav(PREFIX, root));

    server
}

fn home(_req: &mut Request, res: &mut Response) {
    res.html(HOME);
}
