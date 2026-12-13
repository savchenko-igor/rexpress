use std::env;

use basic::{JsonFileSessionStore, app};
use rexpress::HttpServer;

const SESSIONS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/sessions");

fn main() {
    let store = JsonFileSessionStore::new(SESSIONS_DIR).expect("cannot create sessions dir");
    let mut server = app(store);

    server.set_workers(HttpServer::available_cores());

    server.set_keep_alive_timeout(5);
    server.set_header_timeout(10);
    server.set_request_timeout(30);
    server.set_write_timeout(30);
    server.set_max_connections(1000);
    server.set_shutdown_timeout(10);

    if let Ok(proxies) = env::var("TRUSTED_PROXIES") {
        server.set_trusted_proxies(proxies.split(','));
    }

    server.handle_incoming_connections();
}
