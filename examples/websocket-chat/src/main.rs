use rexpress::HttpServer;

fn main() {
    let mut server = websocket_chat::app();
    server.set_workers(HttpServer::available_cores());
    server.handle_incoming_connections();
}
