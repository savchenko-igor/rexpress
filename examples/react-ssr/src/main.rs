use rexpress::HttpServer;

fn main() {
    if !react_ssr::frontend_is_built() {
        eprintln!(
            "Frontend is not built yet. Run:\n  cd {} && npm install && npm run build",
            env!("CARGO_MANIFEST_DIR")
        );
        std::process::exit(1);
    }

    let mut server = react_ssr::app();
    server.set_workers(HttpServer::available_cores());
    server.handle_incoming_connections();
}
