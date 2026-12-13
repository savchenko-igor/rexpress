mod connection;
mod listener;
mod negotiate;
mod pool;
mod proxies;
mod router;
mod routes;
mod signal;
mod static_files;
mod stream;
mod worker;

use std::{
    any::Any,
    collections::{BTreeSet, HashMap},
    net::SocketAddr,
    num::NonZeroUsize,
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, AtomicUsize},
    },
    thread,
    time::Duration,
};

use mio::{Interest, Poll, Token, Waker};

use crate::{
    error::{ErrorHandler, HttpError, IntoResult, default_error_handler},
    http::{AppState, Request, Response, SameSite},
    middleware::{Middleware, MiddlewareFn, Next},
    session::{CookieUpdate, SESSION_COOKIE, SessionStore, Sessions},
    views::{ViewEngine, Views},
    websocket::{self, Event, WebSocket},
};
use pool::HandlerPool;
use proxies::TrustedProxies;
use routes::{Endpoint, Routes};
use static_files::{Mount, Mounts};
pub use static_files::StaticFiles;
pub(crate) use stream::Link;
pub use stream::{BodyReader, BodyWriter};
use worker::Worker;

const STATIC_URL_PREFIX: &str = "/static";

const LISTENER: Token = Token(0);
const WAKER: Token = Token(1);
const FIRST_CONNECTION_TOKEN: usize = 2;

const DEFAULT_MAX_BODY_SIZE: usize = 1024 * 1024;

const MIN_READ_BUFFER: usize = 128 * 1024;

const SESSION_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

const WEBSOCKET_PING_INTERVAL: Duration = Duration::from_secs(30);

const MAX_WEBSOCKET_BACKLOG: usize = 16 * 1024 * 1024;

const SERVER_NAME: &str = "rexpress";

const BUSY_RESPONSE: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nRetry-After: 1\r\nConnection: close\r\n\r\n";

type Handler = Box<dyn Fn(&mut Request, &mut Response) -> crate::Result + Send + Sync>;

type WorkerHook = Box<dyn Fn(usize) + Send + Sync>;

struct Config {
    keep_alive_timeout: Duration,
    header_timeout: Duration,
    request_timeout: Duration,
    write_timeout: Duration,
    linger_timeout: Duration,
    shutdown_timeout: Duration,
    max_connections: usize,
    max_body_size: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            keep_alive_timeout: Duration::from_secs(5),
            header_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            linger_timeout: Duration::from_secs(2),
            shutdown_timeout: Duration::from_secs(10),
            max_connections: 1000,
            max_body_size: DEFAULT_MAX_BODY_SIZE,
        }
    }
}

fn max_read_buffer(max_body: usize) -> usize {
    max_body.saturating_mul(2).max(MIN_READ_BUFFER)
}

enum Flow {
    Keep,
    Close,
}

struct Shared {
    config: Config,
    routes: Routes,
    websockets: HashMap<String, websocket::Handler>,
    middleware: Vec<Middleware>,
    statics: Mounts,
    sessions: Option<Arc<Sessions>>,
    trusted_proxies: TrustedProxies,
    state: Arc<AppState>,
    views: Option<Arc<dyn ViewEngine>>,
    active_connections: Arc<AtomicUsize>,
    next_socket_id: AtomicU64,
    outboxes: Vec<Mutex<Vec<Outgoing>>>,
    returns: Vec<Mutex<Vec<stream::Returned>>>,
    wakers: Vec<Waker>,
    worker_start: Option<WorkerHook>,
    on_error: Box<ErrorHandler>,
}

struct Outgoing {
    path: String,
    message: websocket::Message,
}

impl Shared {
    fn broadcast(&self, path: &str, message: &websocket::Message) {
        for (outbox, waker) in self.outboxes.iter().zip(&self.wakers) {
            outbox
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Outgoing { path: path.to_owned(), message: message.clone() });
            let _ = waker.wake();
        }
    }
}

pub struct HttpServer {
    addr: SocketAddr,
    workers: usize,
    handler_threads: usize,
    config: Config,
    routes: Routes,
    websockets: HashMap<String, websocket::Handler>,
    middleware: Vec<Middleware>,
    statics: Vec<Mount>,
    sessions: Option<Sessions>,
    trusted_proxies: TrustedProxies,
    state: AppState,
    views: Option<Arc<dyn ViewEngine>>,
    worker_start: Option<WorkerHook>,
    on_error: Box<ErrorHandler>,
}

impl HttpServer {
    pub fn new(addr: &str) -> Self {
        let addr = addr
            .parse()
            .unwrap_or_else(|e| panic!("invalid listen address {addr:?}: {e}"));

        Self {
            addr,
            workers: 1,
            handler_threads: 0,
            config: Config::default(),
            routes: Routes::default(),
            websockets: HashMap::new(),
            middleware: Vec::new(),
            statics: Vec::new(),
            sessions: None,
            trusted_proxies: TrustedProxies::default(),
            state: AppState::default(),
            views: None,
            worker_start: None,
            on_error: Box::new(default_error_handler),
        }
    }

    pub fn available_cores() -> usize {
        thread::available_parallelism().map(NonZeroUsize::get).unwrap_or(1)
    }

    pub fn set_workers(&mut self, workers: usize) {
        self.workers = workers.max(1);
    }

    pub fn set_handler_threads(&mut self, threads: usize) {
        self.handler_threads = threads;
    }

    pub fn set_keep_alive_timeout(&mut self, secs: u64) {
        self.config.keep_alive_timeout = Duration::from_secs(secs);
    }

    pub fn set_header_timeout(&mut self, secs: u64) {
        self.config.header_timeout = Duration::from_secs(secs);
    }

    pub fn set_request_timeout(&mut self, secs: u64) {
        self.config.request_timeout = Duration::from_secs(secs);
    }

    pub fn set_write_timeout(&mut self, secs: u64) {
        self.config.write_timeout = Duration::from_secs(secs);
    }

    pub fn set_max_connections(&mut self, max: usize) {
        self.config.max_connections = max;
    }

    pub fn set_max_body_size(&mut self, bytes: usize) {
        self.config.max_body_size = bytes;
    }

    pub fn set_shutdown_timeout(&mut self, secs: u64) {
        self.config.shutdown_timeout = Duration::from_secs(secs);
    }

    pub fn enable_sessions<S: SessionStore + 'static>(&mut self, store: S, ttl_secs: u64) {
        self.sessions = Some(Sessions { store: Box::new(store), ttl_secs });
    }

    pub fn set_trusted_proxies<S: AsRef<str>>(&mut self, proxies: impl IntoIterator<Item = S>) {
        self.trusted_proxies = TrustedProxies::new(proxies);
    }

    pub fn set_state<T: Any + Send + Sync>(&mut self, value: T) {
        self.state.insert(value);
    }

    pub fn set_views(&mut self, dir: impl AsRef<Path>) {
        self.set_view_engine(Views::load(dir.as_ref()));
    }

    pub fn set_view_engine(&mut self, engine: impl ViewEngine) {
        self.views = Some(Arc::new(engine));
    }

    pub fn on_worker_start<F>(&mut self, hook: F)
    where
        F: Fn(usize) + Send + Sync + 'static,
    {
        self.worker_start = Some(Box::new(hook));
    }

    pub fn use_middleware<F, R>(&mut self, prefix: &str, middleware: F)
    where
        F: Fn(&mut Request, &mut Response, Next<'_>) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.add_middleware(Middleware::new(prefix, middleware_fn(middleware)));
    }

    pub fn handle_requests<F, R>(&mut self, prefix: &str, handler: F)
    where
        F: Fn(&mut Request, &mut Response, Next<'_>) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.add_middleware(Middleware::streaming(prefix, middleware_fn(handler)));
    }

    pub fn register_handler<F, R>(&mut self, method: &str, path: &str, handler: F) -> &mut Self
    where
        F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.add_endpoint(path, Some(method), endpoint(Vec::new(), handler));
        self
    }

    pub fn route(&mut self, path: &str) -> Route<'_> {
        Route::new(self, path)
    }

    pub fn mount(&mut self, prefix: &str, router: Router) {
        self.add_router(prefix, router);
    }

    pub fn on_error<F>(&mut self, handler: F)
    where
        F: Fn(&HttpError, &mut Request, &mut Response) + Send + Sync + 'static,
    {
        self.on_error = Box::new(handler);
    }

    pub fn register_websocket<F>(&mut self, path: &str, handler: F)
    where
        F: Fn(&mut WebSocket<'_>, Event) + Send + Sync + 'static,
    {
        self.websockets.insert(path.to_owned(), Arc::new(handler));
    }

    pub fn set_static_directory(&mut self, dir: impl AsRef<Path>) {
        self.serve_static(STATIC_URL_PREFIX, dir);
    }

    pub fn serve_static(&mut self, prefix: &str, dir: impl AsRef<Path>) -> StaticFiles<'_> {
        self.statics.push(Mount::new(prefix, dir.as_ref()));
        StaticFiles::new(self.statics.last_mut().expect("a directory was just added"))
    }

    fn into_shared(self, wakers: Vec<Waker>) -> Shared {
        Shared {
            config: self.config,
            routes: self.routes,
            websockets: self.websockets,
            middleware: self.middleware,
            statics: Mounts::new(self.statics),
            sessions: self.sessions.map(Arc::new),
            trusted_proxies: self.trusted_proxies,
            state: Arc::new(self.state),
            views: self.views,
            active_connections: Arc::new(AtomicUsize::new(0)),
            next_socket_id: AtomicU64::new(1),
            outboxes: wakers.iter().map(|_| Mutex::default()).collect(),
            returns: wakers.iter().map(|_| Mutex::default()).collect(),
            wakers,
            worker_start: self.worker_start,
            on_error: self.on_error,
        }
    }

    pub(crate) fn into_pipeline(self) -> Pipeline {
        let shared = self.into_shared(Vec::new());
        if let Some(hook) = &shared.worker_start {
            hook(0);
        }
        Pipeline { shared }
    }

    pub fn handle_incoming_connections(self) {
        signal::install();

        let mut workers = self.workers;
        if workers > 1 && !listener::REUSEPORT_SUPPORTED {
            eprintln!("SO_REUSEPORT is not used on this platform, running 1 worker");
            workers = 1;
        }

        let mut loops = Vec::with_capacity(workers);
        let mut wakers = Vec::with_capacity(workers);
        for _ in 0..workers {
            let poll = Poll::new().expect("cannot create poll");
            let mut listener = listener::bind(self.addr, workers > 1)
                .unwrap_or_else(|e| panic!("cannot listen on {}: {e}", self.addr));
            poll.registry()
                .register(&mut listener, LISTENER, Interest::READABLE)
                .expect("cannot register listener");
            wakers.push(Waker::new(poll.registry(), WAKER).expect("cannot create waker"));
            loops.push((poll, listener));
        }

        let addr = self.addr;
        let threads = self.handler_threads;
        let shared = Arc::new(self.into_shared(wakers));
        let pool = (threads > 0).then(|| HandlerPool::start(threads, Arc::clone(&shared)));

        eprintln!(
            "listening on http://{addr} with {workers} worker(s){}{}",
            if workers > 1 { " (SO_REUSEPORT)" } else { "" },
            if threads > 0 { format!(" and {threads} handler thread(s)") } else { String::new() }
        );
        shared.statics.log();

        let mut loops = loops.into_iter().enumerate();
        let (_, (main_poll, main_listener)) = loops.next().expect("at least one worker");

        let threads: Vec<_> = loops
            .map(|(id, (poll, listener))| {
                let (shared, pool) = (Arc::clone(&shared), pool.clone());
                thread::Builder::new()
                    .name(format!("worker-{id}"))
                    .spawn(move || Worker::new(id, shared, poll, listener, pool).run())
                    .expect("cannot spawn worker thread")
            })
            .collect();

        Worker::new(0, Arc::clone(&shared), main_poll, main_listener, pool.clone()).run();

        for thread in threads {
            if thread.join().is_err() {
                eprintln!("a worker thread panicked");
            }
        }
        if let Some(pool) = pool {
            pool.close();
        }
        eprintln!("all workers stopped, bye");
    }
}

#[derive(Default)]
pub struct Router {
    routes: Vec<(String, Option<String>, Endpoint)>,
    middleware: Vec<Middleware>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn use_middleware<F, R>(&mut self, prefix: &str, middleware: F)
    where
        F: Fn(&mut Request, &mut Response, Next<'_>) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.add_middleware(Middleware::new(prefix, middleware_fn(middleware)));
    }

    pub fn handle_requests<F, R>(&mut self, prefix: &str, handler: F)
    where
        F: Fn(&mut Request, &mut Response, Next<'_>) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.add_middleware(Middleware::streaming(prefix, middleware_fn(handler)));
    }

    pub fn register_handler<F, R>(&mut self, method: &str, path: &str, handler: F) -> &mut Self
    where
        F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.add_endpoint(path, Some(method), endpoint(Vec::new(), handler));
        self
    }

    pub fn route(&mut self, path: &str) -> Route<'_> {
        Route::new(self, path)
    }

    pub fn mount(&mut self, prefix: &str, router: Router) {
        self.add_router(prefix, router);
    }
}

trait Routing {
    fn add_endpoint(&mut self, path: &str, method: Option<&str>, endpoint: Endpoint);

    fn add_middleware(&mut self, middleware: Middleware);

    fn add_router(&mut self, prefix: &str, router: Router) {
        if routes::check_prefix(prefix) && !router.middleware.is_empty() {
            panic!(
                "mount({prefix:?}): a middleware prefix is fixed text, so the router's middleware cannot go under \
                 a prefix with a parameter; put them on its routes with route(path).with(middleware)"
            );
        }
        for (path, method, endpoint) in router.routes {
            self.add_endpoint(&join(prefix, &path), method.as_deref(), endpoint);
        }
        for middleware in router.middleware {
            self.add_middleware(middleware.under(prefix));
        }
    }
}

impl Routing for HttpServer {
    fn add_endpoint(&mut self, path: &str, method: Option<&str>, endpoint: Endpoint) {
        self.routes.add(path, method, endpoint);
    }

    fn add_middleware(&mut self, middleware: Middleware) {
        self.middleware.push(middleware);
    }
}

impl Routing for Router {
    fn add_endpoint(&mut self, path: &str, method: Option<&str>, endpoint: Endpoint) {
        routes::check(path);
        self.routes.push((path.to_owned(), method.map(str::to_owned), endpoint));
    }

    fn add_middleware(&mut self, middleware: Middleware) {
        self.middleware.push(middleware);
    }
}

pub(crate) fn join(prefix: &str, path: &str) -> String {
    format!("{}/{}", prefix.trim_end_matches('/'), path.trim_start_matches('/'))
}

fn endpoint<F, R>(middleware: Vec<Middleware>, handler: F) -> Endpoint
where
    F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
    R: IntoResult,
{
    Endpoint {
        middleware,
        handler: Box::new(move |req, res| handler(req, res).into_result()),
        max_body_size: None,
    }
}

fn middleware_fn<F, R>(middleware: F) -> MiddlewareFn
where
    F: Fn(&mut Request, &mut Response, Next<'_>) -> R + Send + Sync + 'static,
    R: IntoResult,
{
    Arc::new(move |req: &mut Request, res: &mut Response, next: Next<'_>| middleware(req, res, next).into_result())
}

pub struct Route<'a> {
    target: &'a mut dyn Routing,
    path: String,
    middleware: Vec<Middleware>,
    max_body_size: Option<usize>,
}

impl<'a> Route<'a> {
    fn new(target: &'a mut dyn Routing, path: &str) -> Self {
        Self { target, path: path.to_owned(), middleware: Vec::new(), max_body_size: None }
    }

    pub fn max_body_size(mut self, bytes: usize) -> Self {
        self.max_body_size = Some(bytes);
        self
    }

    pub fn with<F, R>(mut self, middleware: F) -> Self
    where
        F: Fn(&mut Request, &mut Response, Next<'_>) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.middleware.push(Middleware::new("", middleware_fn(middleware)));
        self
    }

    pub fn method<F, R>(self, method: &str, handler: F) -> Self
    where
        F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        self.add(Some(method), handler)
    }

    fn add<F, R>(self, method: Option<&str>, handler: F) -> Self
    where
        F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
        R: IntoResult,
    {
        let mut endpoint = endpoint(self.middleware.clone(), handler);
        endpoint.max_body_size = self.max_body_size;
        self.target.add_endpoint(&self.path, method, endpoint);
        self
    }
}

macro_rules! method_shorthands {
    ($($(#[$doc:meta])* $name:ident => $method:expr;)*) => {
        impl HttpServer {
            $(
                $(#[$doc])*
                pub fn $name<F, R>(&mut self, path: &str, handler: F) -> &mut Self
                where
                    F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
                    R: IntoResult,
                {
                    self.add_endpoint(path, $method, endpoint(Vec::new(), handler));
                    self
                }
            )*
        }

        impl Router {
            $(
                $(#[$doc])*
                pub fn $name<F, R>(&mut self, path: &str, handler: F) -> &mut Self
                where
                    F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
                    R: IntoResult,
                {
                    self.add_endpoint(path, $method, endpoint(Vec::new(), handler));
                    self
                }
            )*
        }

        impl Route<'_> {
            $(
                $(#[$doc])*
                pub fn $name<F, R>(self, handler: F) -> Self
                where
                    F: Fn(&mut Request, &mut Response) -> R + Send + Sync + 'static,
                    R: IntoResult,
                {
                    self.add($method, handler)
                }
            )*
        }
    };
}

method_shorthands! {
    get => Some("GET");
    post => Some("POST");
    put => Some("PUT");
    patch => Some("PATCH");
    delete => Some("DELETE");
    head => Some("HEAD");
    options => Some("OPTIONS");
    all => None;
}

pub(crate) struct Pipeline {
    shared: Shared,
}

impl Pipeline {
    pub(crate) fn dispatch(&self, request: Request) -> Response {
        self.shared.dispatch(0, request)
    }

    pub(crate) fn max_body_size(&self, request: &Request) -> usize {
        self.shared.body_limit(request)
    }

    pub(crate) fn streams(&self, request: &Request) -> bool {
        self.shared.streams(request)
    }
}

fn respond(
    middleware: &[Middleware],
    request: &mut Request,
    sessions: Option<&Arc<Sessions>>,
    views: Option<&Arc<dyn ViewEngine>>,
    terminal: &dyn Fn(&mut Request, &mut Response),
    on_error: &ErrorHandler,
) -> Response {
    request.sessions = sessions.cloned();

    let mut response = Response::new();
    response.views = views.cloned();
    response.link = request.stream.as_ref().and_then(BodyReader::link);
    let chain = AssertUnwindSafe(|| Next::new(middleware, terminal, on_error).run(request, &mut response));
    if panic::catch_unwind(chain).is_err() {
        eprintln!("{} {} panicked -> 500", request.method, request.path);
        response = Response::with_json(500, r#"{"error":"internal server error"}"#);
    }

    set_session_cookie(request, &mut response);
    response
}

fn set_session_cookie(request: &Request, response: &mut Response) {
    let Some(sessions) = &request.sessions else {
        return;
    };
    let (id, max_age) = match (request.cookie_update, &request.session) {
        (CookieUpdate::Set, Some(session)) => (session.id(), sessions.ttl_secs),
        (CookieUpdate::Clear, _) => ("", 0),
        _ => return,
    };
    response.cookie(SESSION_COOKIE, id).max_age(max_age).http_only().same_site(SameSite::Lax);
}

fn allow_header<'a>(methods: impl Iterator<Item = &'a str>) -> String {
    let mut set: BTreeSet<&str> = methods.collect();
    if set.contains("GET") {
        set.insert("HEAD");
    }
    set.insert("OPTIONS");
    set.into_iter().collect::<Vec<_>>().join(", ")
}

fn method_not_allowed(allow: String) -> Response {
    Response::with_text(405, "Method Not Allowed").with_header("Allow", allow)
}

fn allowed(allow: String) -> Response {
    Response::with_status(204).with_header("Allow", allow)
}


#[cfg(test)]
mod tests {
    use std::{collections::HashMap, mem, sync::Mutex};

    use super::*;
    use crate::{
        http::{Body, Parse, RequestParser},
        session::{Session, StoreError, now_secs},
    };

    const ID: &str = "0123456789abcdef0123456789abcdef";

    #[derive(Default)]
    struct Log {
        calls: Vec<&'static str>,
        saved: Option<Session>,
    }

    struct Recorder {
        log: Arc<Mutex<Log>>,
        stored: Option<Session>,
        fail_on: Option<&'static str>,
    }

    impl Recorder {
        fn record(&self, call: &'static str) -> Result<(), StoreError> {
            self.log.lock().unwrap().calls.push(call);
            if self.fail_on == Some(call) { Err("store is down".into()) } else { Ok(()) }
        }
    }

    impl SessionStore for Recorder {
        fn load(&self, _id: &str) -> Result<Option<Session>, StoreError> {
            self.record("load")?;
            Ok(self.stored.clone())
        }

        fn save(&self, session: &Session) -> Result<(), StoreError> {
            self.record("save")?;
            self.log.lock().unwrap().saved = Some(session.clone());
            Ok(())
        }

        fn touch(&self, _session: &Session) -> Result<(), StoreError> {
            self.record("touch")
        }

        fn remove(&self, _id: &str) -> Result<(), StoreError> {
            self.record("remove")
        }

        fn cleanup_expired(&self, _now: u64) -> Result<(), StoreError> {
            self.record("cleanup")
        }
    }

    fn stored(expires_in: i64) -> Option<Session> {
        let data = HashMap::from([("user".to_owned(), "alice".to_owned())]);
        Some(Session::from_parts(ID.to_owned(), data, now_secs().saturating_add_signed(expires_in)))
    }

    fn request(raw: &[u8]) -> Request {
        match RequestParser::default().advance(raw, 1024) {
            Parse::Complete(request, _) => request,
            _ => unreachable!(),
        }
    }

    fn run<F>(stored: Option<Session>, fail_on: Option<&'static str>, handler: F) -> (Response, Log)
    where
        F: Fn(&mut Request, &mut Response) + Send + Sync + 'static,
    {
        let mut request = request(format!("GET / HTTP/1.1\r\nHost: h\r\nCookie: SID={ID}\r\n\r\n").as_bytes());
        let log = Arc::new(Mutex::new(Log::default()));
        let store = Recorder { log: Arc::clone(&log), stored, fail_on };
        let sessions = Arc::new(Sessions { store: Box::new(store), ttl_secs: 100 });
        let response = respond(&[], &mut request, Some(&sessions), None, &handler, &default_error_handler);
        let log = mem::take(&mut *log.lock().unwrap());
        (response, log)
    }

    #[test]
    fn handler_without_body_sends_empty_200() {
        let (response, _) = run(None, None, |_req, _res| {});
        assert_eq!(response.status, 200);
        assert!(matches!(response.body, Body::Empty));
    }

    #[test]
    fn panicking_handler_gets_500() {
        let (response, _) = run(None, None, |_req, res| {
            res.text("partial");
            panic!("boom");
        });
        assert_eq!(response.status, 500);
    }

    #[test]
    fn store_is_not_called_unless_the_handler_asks() {
        let (response, log) = run(stored(90), None, |_req, res| res.text("ok"));
        assert!(log.calls.is_empty());
        assert_eq!(response.header("set-cookie"), None);
    }

    #[test]
    fn fresh_session_is_loaded_without_writes() {
        let (response, log) = run(stored(90), None, |req, res| {
            let user = req.existing_session().unwrap().unwrap().get("user").unwrap().to_owned();
            res.text(user);
        });
        assert!(matches!(&response.body, Body::Bytes(b) if b == b"alice"));
        assert_eq!(log.calls, ["load"]);
        assert_eq!(response.header("set-cookie"), None);
    }

    #[test]
    fn session_past_half_ttl_is_extended_with_touch() {
        let (response, log) = run(stored(40), None, |req, res| {
            let _ = req.existing_session().unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "touch"]);
        assert!(response.header("set-cookie").unwrap().contains("Max-Age=100"));
    }

    #[test]
    fn set_writes_several_values_in_one_save() {
        let (response, log) = run(None, None, |req, res| {
            req.session().unwrap().set([("theme", "dark"), ("lang", "en")]).unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "save"]);
        let saved = log.saved.unwrap();
        assert_eq!((saved.get("theme"), saved.get("lang")), (Some("dark"), Some("en")));
        assert!(response.header("set-cookie").unwrap().contains(saved.id()));
    }

    #[test]
    fn load_error_reaches_the_handler() {
        let (response, log) = run(stored(90), Some("load"), |req, res| match req.session() {
            Ok(_) => res.text("loaded"),
            Err(e) => res.status(418).text(e.to_string()),
        });
        assert_eq!(response.status, 418);
        assert_eq!(log.calls, ["load"]);
    }

    #[test]
    fn failed_set_keeps_old_values_and_reaches_the_handler() {
        let (response, log) = run(stored(90), Some("save"), |req, res| {
            let mut session = req.session().unwrap();
            let result = session.set(("user", "bob"));
            let user = session.get("user").unwrap_or_default().to_owned();
            res.status(if result.is_ok() { 200 } else { 418 }).text(user);
        });
        assert_eq!(response.status, 418);
        assert!(matches!(&response.body, Body::Bytes(b) if b == b"alice"));
        assert_eq!(log.calls, ["load", "save"]);
        assert_eq!(response.header("set-cookie"), None);
    }

    #[test]
    fn regenerate_saves_new_id_before_removing_old() {
        let (response, log) = run(stored(90), None, |req, res| {
            req.existing_session().unwrap().unwrap().regenerate_id().unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "save", "remove"]);
        let cookie = response.header("set-cookie").unwrap();
        assert!(!cookie.contains(ID) && cookie.contains(log.saved.unwrap().id()));
    }

    #[test]
    fn destroy_removes_session_and_clears_cookie() {
        let (response, log) = run(stored(90), None, |req, res| {
            req.existing_session().unwrap().unwrap().destroy().unwrap();
            res.text("ok");
        });
        assert_eq!(log.calls, ["load", "remove"]);
        assert!(response.header("set-cookie").unwrap().contains("Max-Age=0"));
    }

    #[test]
    fn expired_session_is_removed_on_load() {
        let (response, log) = run(stored(-1), None, |req, res| {
            let found = req.existing_session().unwrap().is_some();
            res.status(if found { 500 } else { 200 }).text("ok");
        });
        assert_eq!(response.status, 200);
        assert_eq!(log.calls, ["load", "remove"]);
    }

    #[test]
    fn session_without_enable_sessions_is_an_error() {
        let mut request = request(b"GET / HTTP/1.1\r\nHost: h\r\n\r\n");
        let handler = |req: &mut Request, res: &mut Response| match req.session() {
            Ok(_) => res.text("session"),
            Err(e) => res.status(418).text(e.to_string()),
        };
        assert_eq!(respond(&[], &mut request, None, None, &handler, &default_error_handler).status, 418);
    }
}
