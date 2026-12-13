mod json_session_store;

use std::{path::PathBuf, time::SystemTime};

use rexpress::{HttpError, HttpServer, Request, Response, SessionStore, http::format_http_date};
use serde::Serialize;

pub use json_session_store::JsonFileSessionStore;

const STATIC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/static");
const VIEWS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/views");

const SESSION_TTL_SECS: u64 = 30 * 60;

#[derive(Serialize)]
struct User {
    id: u32,
    name: &'static str,
}

const USERS: [User; 2] = [User { id: 1, name: "alice" }, User { id: 2, name: "bob" }];

#[derive(Serialize)]
struct Status {
    status: &'static str,
    server: &'static str,
    version: &'static str,
    worker: usize,
}

#[derive(Serialize)]
struct Visits {
    visits: u64,
}

#[derive(Serialize)]
struct Account<'a> {
    user: &'a str,
    visits: u64,
}

#[derive(Serialize)]
struct LoggedIn<'a> {
    user: &'a str,
}

#[derive(Serialize)]
struct Me<'a> {
    user: &'a str,
    login_time: &'a str,
    login_ip: &'a str,
}

pub fn app(store: impl SessionStore + 'static) -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7878");

    server.enable_sessions(store, SESSION_TTL_SECS);
    server.set_static_directory(STATIC_DIR);
    server.set_views(VIEWS_DIR);

    server.get("/", |_req, res| Ok(res.send_file(page("index.html"))?));
    server.get("/login", login_page);
    server.get("/account", account_page);

    server.get("/api/status", |req, res| {
        let version = env!("CARGO_PKG_VERSION");
        res.json(&Status { status: "ok", server: "rexpress", version, worker: req.worker() });
    });

    server.get("/api/users", |_req, res| res.json(&USERS));
    server.get("/api/users/:id", user);

    server.get("/api/stream", |_req, res| {
        let lines = (1..=10_000).map(|n| format!("{{\"n\":{n},\"square\":{}}}\n", n * n));
        res.content_type("application/x-ndjson").stream(lines);
    });

    server.get("/api/visits", visits);
    server.post("/api/login", login);
    server.get("/api/me", me);
    server.post("/api/logout", logout);

    server
}

fn page(name: &str) -> PathBuf {
    PathBuf::from(STATIC_DIR).join(name)
}

fn user(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let id: Option<u32> = req.params["id"].parse().ok();
    let Some(user) = USERS.iter().find(|user| Some(user.id) == id) else {
        return Err(HttpError::not_found("no such user"));
    };
    res.json(user);
    Ok(())
}

fn login_page(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let logged_in = req.existing_session()?.is_some_and(|s| s.get("user").is_some());
    if logged_in {
        res.redirect("/account");
        return Ok(());
    }
    res.send_file(page("login.html"))?;
    Ok(())
}

fn account_page(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let Some(mut session) = req.existing_session()? else {
        res.redirect("/login");
        return Ok(());
    };
    let Some(user) = session.get("user").map(str::to_owned) else {
        res.redirect("/login");
        return Ok(());
    };

    let views = session
        .get("account_views")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    session.set(("account_views", views.to_string()))?;

    res.render("account", &Account { user: &user, visits: views })
}

fn visits(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let mut session = req.session()?;
    let visits = session
        .get("visits")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    session.set(("visits", visits.to_string()))?;
    res.json(&Visits { visits });
    Ok(())
}

fn login(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let name = req.body_str().trim().to_owned();
    if name.is_empty() {
        return Err(HttpError::bad_request("empty name"));
    }
    let ip = req.ip().to_string();
    let mut session = req.session()?;
    session.regenerate_id()?;
    let now = format_http_date(SystemTime::now());
    session.set([("user", name.clone()), ("login_time", now), ("login_ip", ip)])?;
    res.cookie("user", &name).max_age(SESSION_TTL_SECS);
    res.json(&LoggedIn { user: &name });
    Ok(())
}

fn me(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let session = req.existing_session()?;
    let Some(user) = session.as_ref().and_then(|s| s.get("user")) else {
        return Err(HttpError::unauthorized("not logged in"));
    };
    let login_time = session.as_ref().and_then(|s| s.get("login_time")).unwrap_or_default();
    let login_ip = session.as_ref().and_then(|s| s.get("login_ip")).unwrap_or_default();
    res.json(&Me { user, login_time, login_ip });
    Ok(())
}

fn logout(req: &mut Request, res: &mut Response) -> rexpress::Result {
    if let Some(mut session) = req.existing_session()? {
        session.destroy()?;
    }
    res.clear_cookie("user");
    res.json_text(r#"{"ok":true}"#);
    Ok(())
}
