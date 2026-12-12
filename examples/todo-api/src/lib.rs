use std::sync::{Arc, Mutex, PoisonError};

use rexpress::{HttpError, HttpServer, Request, Response};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Todo {
    pub id: u64,
    pub title: String,
    pub done: bool,
}

#[derive(Serialize, Deserialize)]
pub struct NewTodo {
    pub title: String,
}

#[derive(Serialize, Deserialize, Default)]
pub struct TodoChanges {
    pub title: Option<String>,
    pub done: Option<bool>,
}

#[derive(Deserialize)]
struct Filter {
    done: Option<bool>,
}

struct Todos {
    list: Vec<Todo>,
    next_id: u64,
}

#[derive(Clone)]
struct Store(Arc<Mutex<Todos>>);

impl Store {
    fn with<F>(&self, handler: F) -> impl Fn(&mut Request, &mut Response) -> rexpress::Result + Send + Sync + 'static
    where
        F: Fn(&mut Todos, &mut Request, &mut Response) -> rexpress::Result + Send + Sync + 'static,
    {
        let store = self.clone();
        move |req, res| handler(&mut store.0.lock().unwrap_or_else(PoisonError::into_inner), req, res)
    }
}

pub fn app() -> HttpServer {
    let store = Store(Arc::new(Mutex::new(Todos { list: Vec::new(), next_id: 1 })));
    let mut server = HttpServer::new("127.0.0.1:7883");

    server.get("/todos", store.with(list));
    server.post("/todos", store.with(create));
    server.get("/todos/:id", store.with(show));
    server.patch("/todos/:id", store.with(update));
    server.delete("/todos/:id", store.with(remove));

    server
}

fn list(todos: &mut Todos, req: &mut Request, res: &mut Response) -> rexpress::Result {
    let filter: Filter = req.query_as()?;
    let found: Vec<&Todo> = todos.list.iter().filter(|todo| filter.done.is_none_or(|done| todo.done == done)).collect();
    res.json(&found);
    Ok(())
}

fn create(todos: &mut Todos, req: &mut Request, res: &mut Response) -> rexpress::Result {
    let new: NewTodo = req.json()?;
    let todo = Todo { id: todos.next_id, title: checked(new.title)?, done: false };
    todos.next_id += 1;
    res.status(201).set_header("Location", format!("/todos/{}", todo.id)).json(&todo);
    todos.list.push(todo);
    Ok(())
}

fn show(todos: &mut Todos, req: &mut Request, res: &mut Response) -> rexpress::Result {
    let index = position(todos, req)?;
    res.json(&todos.list[index]);
    Ok(())
}

fn update(todos: &mut Todos, req: &mut Request, res: &mut Response) -> rexpress::Result {
    let index = position(todos, req)?;
    let changes: TodoChanges = req.json()?;
    let todo = &mut todos.list[index];
    if let Some(title) = changes.title {
        todo.title = checked(title)?;
    }
    if let Some(done) = changes.done {
        todo.done = done;
    }
    res.json(todo);
    Ok(())
}

fn remove(todos: &mut Todos, req: &mut Request, res: &mut Response) -> rexpress::Result {
    let index = position(todos, req)?;
    todos.list.remove(index);
    res.status(204);
    Ok(())
}

fn position(todos: &Todos, req: &Request) -> rexpress::Result<usize> {
    let id = &req.params["id"];
    id.parse::<u64>()
        .ok()
        .and_then(|id| todos.list.iter().position(|todo| todo.id == id))
        .ok_or_else(|| HttpError::not_found(format!("no todo {id}")))
}

fn checked(title: String) -> rexpress::Result<String> {
    match title.trim() {
        "" => Err(HttpError::unprocessable("the title is empty")),
        trimmed => Ok(trimmed.to_owned()),
    }
}
