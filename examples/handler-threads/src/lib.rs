mod db;

use std::{sync::Arc, thread};

use rexpress::{HttpError, HttpServer};
use serde::Serialize;

pub use db::{Conn, Db, DbError, User};

#[derive(Serialize)]
struct Health<'a> {
    status: &'a str,
    thread: &'a str,
}

pub fn app(db: Db) -> HttpServer {
    let db = Arc::new(db);
    let mut server = HttpServer::new("127.0.0.1:7884");

    server.get("/users/:id", move |req, res| {
        let id: u32 = req.params["id"].parse().map_err(|_| HttpError::not_found("no such user"))?;
        let user = db.get()?.find_user(id)?.ok_or_else(|| HttpError::not_found("no such user"))?;
        res.json(&user);
        Ok(())
    });

    server.get("/health", |_req, res| {
        let thread = thread::current();
        res.json(&Health { status: "ok", thread: thread.name().unwrap_or("unnamed") });
    });

    server
}
