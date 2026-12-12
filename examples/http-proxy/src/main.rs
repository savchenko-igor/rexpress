use std::{env, process, time::Duration};

use rexpress::HttpServer;

fn main() {
    let mut upstream = None;
    let mut verbose = false;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--verbose" | "-v" => verbose = true,
            _ if upstream.is_none() && arg.starts_with("http://") => upstream = Some(arg),
            _ => usage(),
        }
    }
    let Some(upstream) = upstream else { usage() };

    eprintln!("passing requests on to {upstream}");
    let mut server = http_proxy::app(&upstream, Duration::from_secs(30), verbose);
    server.set_workers(HttpServer::available_cores());
    server.handle_incoming_connections();
}

fn usage() -> ! {
    eprintln!("usage: http-proxy http://host:port [--verbose]");
    process::exit(2);
}
