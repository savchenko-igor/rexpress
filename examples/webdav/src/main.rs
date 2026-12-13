use std::{env, fs};

use rexpress::HttpServer;

fn main() {
    let setting = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.to_owned());
    let root = setting("WEBDAV_ROOT", concat!(env!("CARGO_MANIFEST_DIR"), "/files"));
    let user = setting("WEBDAV_USER", "ann");
    let password = setting("WEBDAV_PASSWORD", "secret");
    fs::create_dir_all(&root).unwrap_or_else(|e| panic!("can not create the folder {root}: {e}"));
    println!("WebDAV: http://127.0.0.1:7887{}/ as {user} / {password}, files in {root}", webdav::PREFIX);

    let mut server = webdav::app(&root, &user, &password);
    server.set_workers(HttpServer::available_cores());
    server.handle_incoming_connections();
}
