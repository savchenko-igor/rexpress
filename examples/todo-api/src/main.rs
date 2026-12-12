use rexpress::HttpServer;

fn main() {
    let mut server = todo_api::app();
    server.set_workers(HttpServer::available_cores());
    server.handle_incoming_connections();
}
