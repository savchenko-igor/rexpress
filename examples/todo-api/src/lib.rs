mod todos;

use rexpress::HttpServer;

pub use todos::{NewTodo, Todo, TodoChanges};

pub fn app() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7883");
    server.mount("/todos", todos::router());
    server
}
