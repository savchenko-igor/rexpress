use std::{env, process, time::Duration};

use handler_threads::{Db, app};
use rexpress::HttpServer;

const HANDLER_THREADS: usize = 128;

fn main() {
    let mut server = app(Db::new(32, Duration::from_millis(5)));
    server.set_workers(HttpServer::available_cores());
    server.set_handler_threads(handler_threads());
    server.handle_incoming_connections();
}

fn handler_threads() -> usize {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => HANDLER_THREADS,
        ["--handler-threads", threads] => threads.parse().unwrap_or_else(|_| usage()),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: handler-threads [--handler-threads N]; 0 runs handlers on the event loops");
    process::exit(2);
}
