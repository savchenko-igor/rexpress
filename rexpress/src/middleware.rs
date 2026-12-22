mod basic_auth;
mod cors;
pub(crate) mod digest_auth;
mod headers;
mod logger;
mod rate_limit;

use std::sync::Arc;

use crate::{
    error::{ErrorHandler, Result, run_guarded},
    http::{self, Request, Response},
};

pub use basic_auth::{BasicAuth, basic_auth};
pub use cors::{Cors, cors};
pub use digest_auth::{DigestAuth, digest_auth};
pub use headers::{content_security_policy, hsts, security_headers};
pub use logger::logger;
pub use rate_limit::rate_limit;

pub(crate) type MiddlewareFn = Arc<dyn for<'a> Fn(&mut Request, &mut Response, Next<'a>) -> Result + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Middleware {
    prefix: String,
    run: MiddlewareFn,
    streams: bool,
}

impl Middleware {
    pub(crate) fn new(prefix: &str, run: MiddlewareFn) -> Self {
        Self { prefix: prefix.trim_end_matches('/').to_owned(), run, streams: false }
    }

    pub(crate) fn streaming(prefix: &str, run: MiddlewareFn) -> Self {
        Self { streams: true, ..Self::new(prefix, run) }
    }

    pub(crate) fn under(self, prefix: &str) -> Self {
        Self { streams: self.streams, ..Self::new(&crate::server::join(prefix, &self.prefix), self.run) }
    }

    pub(crate) fn streams_for(&self, path: &str) -> bool {
        self.streams && self.matches(path)
    }

    fn matches(&self, path: &str) -> bool {
        self.prefix.is_empty()
            || path
                .strip_prefix(self.prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
}

pub struct Next<'a> {
    chain: &'a [Middleware],
    terminal: &'a dyn Fn(&mut Request, &mut Response),
    on_error: &'a ErrorHandler,
    collect: bool,
}

impl<'a> Next<'a> {
    pub(crate) fn new(
        chain: &'a [Middleware],
        terminal: &'a dyn Fn(&mut Request, &mut Response),
        on_error: &'a ErrorHandler,
    ) -> Self {
        Self { chain, terminal, on_error, collect: false }
    }

    pub fn run(self, req: &mut Request, res: &mut Response) {
        let found = self.chain.iter().position(|m| m.matches(&req.path));
        if (self.collect || found.is_none())
            && let Err(status) = req.collect_body()
        {
            return res.adopt(Response::with_text(status, http::reason_phrase(status)));
        }
        match found {
            Some(i) => {
                let middleware = &self.chain[i];
                let rest = Next { chain: &self.chain[i + 1..], collect: middleware.streams, ..self };
                run_guarded(self.on_error, req, res, |req, res| (middleware.run)(req, res, rest));
            }
            None => (self.terminal)(req, res),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{
        HttpError,
        error::default_error_handler,
        http::{Parse, RequestParser},
    };

    fn request(path: &str) -> Request {
        let raw = format!("GET {path} HTTP/1.1\r\nHost: h\r\n\r\n");
        match RequestParser::default().advance(raw.as_bytes(), 1024) {
            Parse::Complete(request, _) => request,
            _ => unreachable!(),
        }
    }

    fn noop(_req: &mut Request, _res: &mut Response, next: Next<'_>) -> Result {
        let _ = next;
        Ok(())
    }

    fn run(chain: &[Middleware], terminal: &dyn Fn(&mut Request, &mut Response), path: &str) -> Response {
        let mut res = Response::new();
        Next::new(chain, terminal, &default_error_handler).run(&mut request(path), &mut res);
        res
    }

    #[test]
    fn prefix_matches_whole_segments() {
        let account = Middleware::new("/account/", Arc::new(noop));
        assert!(account.matches("/account"));
        assert!(account.matches("/account/settings"));
        assert!(!account.matches("/accounts"));
        assert!(!account.matches("/"));

        let root = Middleware::new("/", Arc::new(noop));
        assert!(root.matches("/") && root.matches("/anything/here"));
    }

    #[test]
    fn a_router_middleware_goes_under_the_prefix_of_its_mount() {
        let under = |mount: &str, prefix: &str| Middleware::new(prefix, Arc::new(noop)).under(mount).prefix;
        assert_eq!(under("/api", "/admin"), "/api/admin");
        assert_eq!(under("/api/", "/"), "/api");
        assert_eq!(under("/", "/admin/"), "/admin");
        assert_eq!(under("/", "/"), "", "the whole site");
        assert_eq!(under("/api", "admin"), "/api/admin");
    }

    #[test]
    fn chain_runs_in_order_and_can_stop() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (a, b) = (Arc::clone(&log), Arc::clone(&log));
        let chain = [
            Middleware::new(
                "/",
                Arc::new(move |req, res, next| {
                    a.lock().unwrap().push("logger before");
                    next.run(req, res);
                    a.lock().unwrap().push("logger after");
                    Ok(())
                }),
            ),
            Middleware::new(
                "/account",
                Arc::new(move |req, res, next| {
                    b.lock().unwrap().push("auth");
                    if req.path == "/account/open" {
                        req.locals.insert("user".to_owned(), "alice".to_owned());
                        next.run(req, res);
                    } else {
                        res.status(401).text("login first");
                    }
                    Ok(())
                }),
            ),
        ];
        let handler_log = Arc::clone(&log);
        let terminal = move |req: &mut Request, res: &mut Response| {
            handler_log.lock().unwrap().push("handler");
            res.text(req.locals.get::<String>("user").cloned().unwrap_or_default());
        };

        assert_eq!(run(&chain, &terminal, "/account/secret").status, 401);
        assert_eq!(*log.lock().unwrap(), ["logger before", "auth", "logger after"]);

        log.lock().unwrap().clear();
        assert_eq!(run(&chain, &terminal, "/account/open").status, 200);
        assert_eq!(*log.lock().unwrap(), ["logger before", "auth", "handler", "logger after"]);

        log.lock().unwrap().clear();
        run(&chain, &terminal, "/public");
        assert_eq!(*log.lock().unwrap(), ["logger before", "handler", "logger after"]);
    }

    #[test]
    fn an_error_or_a_panic_in_a_middleware_is_answered_and_outer_middleware_see_it() {
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&statuses);
        let chain = [
            Middleware::new(
                "/",
                Arc::new(move |req, res, next| {
                    next.run(req, res);
                    seen.lock().unwrap().push(res.status);
                    Ok(())
                }),
            ),
            Middleware::new("/denied", Arc::new(|_req, _res, _next| Err(HttpError::forbidden("no entry")))),
            Middleware::new("/broken", Arc::new(|_req, _res, _next| panic!("middleware bug"))),
        ];
        let terminal = |_req: &mut Request, res: &mut Response| res.text("handler");

        assert_eq!(run(&chain, &terminal, "/denied").status, 403);
        assert_eq!(run(&chain, &terminal, "/broken").status, 500);
        assert_eq!(run(&chain, &terminal, "/open").status, 200);
        assert_eq!(*statuses.lock().unwrap(), [403, 500, 200]);
    }
}
