use crate::{Next, Request, Response};

pub struct Cors {
    origins: Vec<String>,
    methods: String,
    headers: Option<String>,
    expose: Option<String>,
    max_age: Option<u64>,
    credentials: bool,
}

impl Cors {
    pub fn new() -> Self {
        Self {
            origins: Vec::new(),
            methods: "GET, HEAD, PUT, PATCH, POST, DELETE".to_owned(),
            headers: None,
            expose: None,
            max_age: None,
            credentials: false,
        }
    }

    pub fn origin(mut self, origin: &str) -> Self {
        self.origins.push(origin.to_owned());
        self
    }

    pub fn methods(mut self, methods: &[&str]) -> Self {
        self.methods = methods.join(", ");
        self
    }

    pub fn headers(mut self, headers: &[&str]) -> Self {
        self.headers = Some(headers.join(", "));
        self
    }

    pub fn expose(mut self, headers: &[&str]) -> Self {
        self.expose = Some(headers.join(", "));
        self
    }

    pub fn max_age(mut self, secs: u64) -> Self {
        self.max_age = Some(secs);
        self
    }

    pub fn credentials(mut self) -> Self {
        self.credentials = true;
        self
    }
}

impl Default for Cors {
    fn default() -> Self {
        Self::new()
    }
}

pub fn cors(options: Cors) -> impl Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static {
    if options.credentials && options.origins.is_empty() {
        panic!(r#"cors: credentials need a list of origins, such as Cors::new().origin("https://app.example.com")"#);
    }
    move |req, res, next| {
        let allowed = if options.origins.is_empty() {
            Some("*".to_owned())
        } else {
            res.append_header("Vary", "Origin");
            req.header("origin").filter(|origin| options.origins.iter().any(|o| o == origin)).map(str::to_owned)
        };
        let Some(allowed) = allowed else {
            return next.run(req, res);
        };
        res.set_header("Access-Control-Allow-Origin", allowed);
        if options.credentials {
            res.set_header("Access-Control-Allow-Credentials", "true");
        }
        if req.method != "OPTIONS" || req.header("access-control-request-method").is_none() {
            if let Some(expose) = &options.expose {
                res.set_header("Access-Control-Expose-Headers", expose.as_str());
            }
            return next.run(req, res);
        }
        res.set_header("Access-Control-Allow-Methods", options.methods.as_str());
        if let Some(headers) = &options.headers {
            res.set_header("Access-Control-Allow-Headers", headers.as_str());
        } else {
            res.append_header("Vary", "Access-Control-Request-Headers");
            if let Some(asked) = req.header("access-control-request-headers") {
                res.set_header("Access-Control-Allow-Headers", asked);
            }
        }
        if let Some(secs) = options.max_age {
            res.set_header("Access-Control-Max-Age", secs.to_string());
        }
        res.status(204);
    }
}
