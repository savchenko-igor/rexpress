use std::env;

use rexpress::HttpServer;

fn main() {
    let target = env::var("RELAY_TO").unwrap_or_else(|_| {
        stream_relay::meter("127.0.0.1:7889").unwrap_or_else(|e| panic!("cannot start the meter on port 7889: {e}"))
    });
    println!("relay: http://127.0.0.1:7888/relay -> {target}");
    let mut server = stream_relay::app("127.0.0.1:7888", &target);
    server.set_workers(HttpServer::available_cores());
    server.handle_incoming_connections();
}
