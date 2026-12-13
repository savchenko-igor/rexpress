mod todos;

use rexpress::{
    HttpServer,
    middleware::{Cors, cors},
};

pub use todos::{NewTodo, Todo, TodoChanges};

pub fn app() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7883");
    let frontend = Cors::new().origin("http://localhost:5173").expose(&["Location"]).max_age(600);
    server.use_middleware("/todos", cors(frontend));
    server.mount("/todos", todos::router());
    server
}
