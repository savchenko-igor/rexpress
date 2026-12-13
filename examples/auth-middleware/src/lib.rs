use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Instant,
};

use rexpress::{HttpError, HttpServer, MemorySessionStore, Next, Request, Response, html_escape};
use serde::{Deserialize, Serialize};

const STATIC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/static");

const HOME_PAGE: &str = include_str!("../pages/index.html");
const LOGIN_PAGE: &str = include_str!("../pages/login.html");
const ACCOUNT_PAGE: &str = include_str!("../pages/account.html");

const LOGIN_PATH: &str = "/account/login";
const ACCOUNT_PATH: &str = "/account/index";
const MAX_NAME_LEN: usize = 40;

struct Account {
    password: &'static str,
    name: String,
}

struct Users {
    accounts: Mutex<HashMap<&'static str, Account>>,
}

struct User {
    login: String,
    name: String,
}

impl Users {
    fn new() -> Self {
        let accounts = [("alice", "wonderland", "Alice"), ("bob", "builder", "Bob")]
            .into_iter()
            .map(|(login, password, name)| (login, Account { password, name: name.to_owned() }))
            .collect();
        Self { accounts: Mutex::new(accounts) }
    }

    fn accounts(&self) -> MutexGuard<'_, HashMap<&'static str, Account>> {
        self.accounts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check(&self, login: &str, password: &str) -> bool {
        self.accounts()
            .iter()
            .fold(false, |found, (l, a)| found | (same(l, login) & same(a.password, password)))
    }

    fn name(&self, login: &str) -> Option<String> {
        self.accounts().get(login).map(|a| a.name.clone())
    }

    fn rename(&self, login: &str, name: String) -> bool {
        match self.accounts().get_mut(login) {
            Some(account) => {
                account.name = name;
                true
            }
            None => false,
        }
    }
}

pub fn app() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7880");
    server.enable_sessions(MemorySessionStore::new(), 30 * 60);
    server.set_static_directory(STATIC_DIR);
    server.set_state(Users::new());

    server.use_middleware("/", log_request);
    server.use_middleware("/account", require_login);

    server.get("/", |_req, res| res.html(HOME_PAGE));
    server.get("/account", |_req, res| res.redirect(ACCOUNT_PATH));

    server.route(LOGIN_PATH).get(login_page).post(login);
    server.get(ACCOUNT_PATH, account_page);
    server.post("/account/changeName", change_name);
    server.post("/account/logout", logout);

    server
}

fn log_request(req: &mut Request, res: &mut Response, next: Next<'_>) {
    let started = Instant::now();
    next.run(req, res);
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    eprintln!("[w{}] {} {} -> {} in {ms:.2} ms", req.worker(), req.method, req.path, res.status_code());
}

fn require_login(req: &mut Request, res: &mut Response, next: Next<'_>) {
    if req.path == LOGIN_PATH {
        return next.run(req, res);
    }
    let login = match req.existing_session() {
        Ok(session) => session.and_then(|s| s.get("login").map(str::to_owned)),
        Err(e) => {
            eprintln!("session store: {e}");
            return res.status(503).text("Sessions are unavailable, try again later");
        }
    };
    match login {
        Some(login) => {
            let name = req.state::<Users>().name(&login).unwrap_or_default();
            req.locals.insert("user", User { login, name });
            next.run(req, res);
        }
        None if matches!(req.method.as_str(), "GET" | "HEAD") => {
            res.redirect(&format!("{LOGIN_PATH}?next={}", percent_encode(&req.path)));
        }
        None => res.status(401).json_text(r#"{"error":"log in first"}"#),
    }
}

fn login_page(req: &mut Request, res: &mut Response) {
    let next = safe_next(req.query_param("next").as_deref());
    let logged_in = req.existing_session().ok().flatten().is_some_and(|s| s.get("login").is_some());
    if logged_in {
        return res.redirect(&next);
    }
    res.html(render_login(&next, ""));
}

fn login(req: &mut Request, res: &mut Response) {
    let users = req.state::<Users>();
    let form = req.form();
    let next = safe_next(form.get("next").map(String::as_str));
    let login = form.get("login").map(String::as_str).unwrap_or_default();
    let password = form.get("password").map(String::as_str).unwrap_or_default();

    if !users.check(login, password) {
        return res.status(401).html(render_login(&next, "Wrong login or password"));
    }

    let saved = req.session().and_then(|mut session| {
        session.regenerate_id()?;
        session.set(("login", login))
    });
    match saved {
        Ok(()) => res.redirect(&next),
        Err(e) => {
            eprintln!("session store: {e}");
            res.status(503).html(render_login(&next, "Sessions are unavailable, try again later"));
        }
    }
}

fn account_page(req: &mut Request, res: &mut Response) {
    let Some(user) = req.locals.get::<User>("user") else {
        return res.redirect(LOGIN_PATH);
    };
    res.html(
        ACCOUNT_PAGE
            .replace("{{login}}", &html_escape(&user.login))
            .replace("{{name}}", &html_escape(&user.name)),
    );
}

#[derive(Deserialize)]
struct NameChange {
    name: String,
}

#[derive(Serialize)]
struct Renamed<'a> {
    login: &'a str,
    name: &'a str,
}

fn change_name(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let user = req.locals.get::<User>("user").ok_or_else(|| HttpError::unauthorized("log in first"))?;
    let name = req.json::<NameChange>()?.name.trim().to_owned();

    if name.is_empty() || name.chars().count() > MAX_NAME_LEN {
        return Err(HttpError::bad_request(format!("name must be 1 to {MAX_NAME_LEN} characters")));
    }
    if !req.state::<Users>().rename(&user.login, name.clone()) {
        return Err(HttpError::not_found("account not found"));
    }
    res.json(&Renamed { login: &user.login, name: &name });
    Ok(())
}

fn logout(req: &mut Request, res: &mut Response) {
    let destroyed = match req.existing_session() {
        Ok(Some(mut session)) => session.destroy(),
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    match destroyed {
        Ok(()) => res.redirect("/"),
        Err(e) => {
            eprintln!("session store: {e}");
            res.status(503).text("Could not log out, try again later");
        }
    }
}

fn render_login(next: &str, error: &str) -> String {
    LOGIN_PAGE
        .replace("{{next}}", &html_escape(next))
        .replace("{{error}}", &html_escape(error))
}

fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(path) if path.starts_with('/') && !path.starts_with("//") && !path.contains('\\') => path.to_owned(),
        _ => ACCOUNT_PATH.to_owned(),
    }
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_only_allows_local_paths() {
        assert_eq!(safe_next(Some("/account/index")), "/account/index");
        assert_eq!(safe_next(Some("//evil.example")), ACCOUNT_PATH);
        assert_eq!(safe_next(Some("https://evil.example")), ACCOUNT_PATH);
        assert_eq!(safe_next(None), ACCOUNT_PATH);
        assert_eq!(percent_encode("/account/a b"), "/account/a%20b");
    }

    #[test]
    fn users_are_checked_and_renamed() {
        let users = Users::new();
        assert!(users.check("alice", "wonderland"));
        assert!(!users.check("alice", "builder"));
        assert!(!users.check("eve", ""));
        assert!(users.rename("alice", "Queen Alice".to_owned()));
        assert_eq!(users.name("alice").as_deref(), Some("Queen Alice"));
        assert!(!users.rename("eve", "Eve".to_owned()));
    }
}
