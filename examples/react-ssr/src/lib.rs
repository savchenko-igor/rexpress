mod ssr;

pub use ssr::init_v8_for_tests;

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::Arc,
    time::{Instant, SystemTime},
};

use rexpress::{
    HttpError, HttpServer, MemorySessionStore, Request, Response, StoreError, ViewEngine, http::format_http_date,
    json::Value,
};

const DIST_CLIENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/client");
const PAGE_TEMPLATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/client/index.html");
const SSR_BUNDLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/server/ssr.js");

pub fn frontend_is_built() -> bool {
    Path::new(DIST_CLIENT).is_dir() && Path::new(SSR_BUNDLE).is_file()
}

struct ReactSsr {
    bundle: Arc<str>,
    template: String,
}

impl ViewEngine for ReactSsr {
    fn render(&self, view: &str, data: Value) -> Result<String, HttpError> {
        if view != "App" {
            return Err(format!("no view {view:?}: the SSR bundle renders App").into());
        }
        let props = props_json(data);
        match ssr::render(&self.bundle, &props) {
            Ok(rendered) => {
                if let Some(warmup) = rendered.warmup_ms {
                    eprintln!("SSR: V8 warmed up on request in {warmup:.1} ms");
                }
                Ok(self.page(&rendered.html, &props))
            }
            Err(error) => {
                eprintln!("SSR error, falling back to CSR: {error}");
                Ok(self.page("", &props.replacen(r#""rendering":"ssr""#, r#""rendering":"csr""#, 1)))
            }
        }
    }
}

impl ReactSsr {
    fn page(&self, app_html: &str, props: &str) -> String {
        self.template.replace("<!--app-html-->", app_html).replace("<!--app-props-->", props)
    }
}

pub fn app() -> HttpServer {
    ssr::init_v8();
    let bundle: Arc<str> = fs::read_to_string(SSR_BUNDLE).expect("cannot read SSR bundle").into();
    let template = fs::read_to_string(PAGE_TEMPLATE).expect("cannot read page template");

    let mut server = HttpServer::new("127.0.0.1:7879");

    server.enable_sessions(MemorySessionStore::new(), 30 * 60);

    server.set_static_directory(DIST_CLIENT);

    server.set_view_engine(ReactSsr { bundle: Arc::clone(&bundle), template });

    server.on_worker_start(move |worker| {
        match ssr::warm_up(&bundle, &props_json(props("/", 1))) {
            Ok(ms) => eprintln!("[w{worker}] SSR: V8 warmed up in {ms:.1} ms"),
            Err(error) => eprintln!("[w{worker}] SSR warm-up failed, pages fall back to CSR: {error}"),
        }
    });

    server.get("/", page);

    server
}

fn page(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let visits = count_visit(req).unwrap_or_else(|error| {
        eprintln!("[w{}] session store: {error}", req.worker());
        0
    });
    let started = Instant::now();
    res.render("App", props(&req.path, visits))?;
    res.set_header("Server-Timing", format!("ssr;dur={:.3}", started.elapsed().as_secs_f64() * 1000.0));
    Ok(())
}

fn count_visit(req: &mut Request) -> Result<u64, StoreError> {
    let mut session = req.session()?;
    let visits = session
        .get("visits")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    session.set(("visits", visits.to_string()))?;
    Ok(visits)
}

fn props(url: &str, visits: u64) -> Value {
    let items = [
        "Rust server: keep-alive, gzip, one thread per core",
        "React bundle built with esbuild",
        "HTML rendered in V8 inside the server",
    ];
    Value::Object(BTreeMap::from([
        ("url".to_owned(), Value::String(url.to_owned())),
        ("serverTime".to_owned(), Value::String(format_http_date(SystemTime::now()))),
        ("rendering".to_owned(), Value::String("ssr".to_owned())),
        ("visits".to_owned(), Value::Number(visits as f64)),
        (
            "items".to_owned(),
            Value::Array(items.iter().map(|s| Value::String((*s).to_owned())).collect()),
        ),
    ]))
}

fn props_json(props: Value) -> String {
    props.to_string().replace('<', "\\u003c")
}
