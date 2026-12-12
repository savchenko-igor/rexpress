mod exchange;
mod url;

use std::{
    error::Error,
    fmt,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use crate::{
    http, json,
    message::{self, method_shorthands, request_builder, response_accessors},
};
use exchange::{Exchange, Pool};
use url::Url;

#[derive(Clone, Copy, Debug)]
struct Settings {
    timeout: Option<Duration>,
    connect_timeout: Duration,
    read_timeout: Duration,
    max_body_size: usize,
    max_redirects: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            timeout: None,
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            max_body_size: 16 * 1024 * 1024,
            max_redirects: 0,
        }
    }
}

#[derive(Clone, Default)]
pub struct HttpClient {
    settings: Settings,
    pool: Arc<Pool>,
}

impl HttpClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        assert!(!timeout.is_zero(), "HttpClient::timeout: the timeout is zero");
        self.settings.timeout = Some(timeout);
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        assert!(!timeout.is_zero(), "HttpClient::connect_timeout: the timeout is zero");
        self.settings.connect_timeout = timeout;
        self
    }

    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        assert!(!timeout.is_zero(), "HttpClient::read_timeout: the timeout is zero");
        self.settings.read_timeout = timeout;
        self
    }

    pub fn max_body_size(mut self, bytes: usize) -> Self {
        self.settings.max_body_size = bytes;
        self
    }

    pub fn follow_redirects(mut self, max: usize) -> Self {
        self.settings.max_redirects = max;
        self
    }

    method_shorthands!(url -> ClientRequest<'_>);

    pub fn request(&self, method: &str, url: &str) -> ClientRequest<'_> {
        ClientRequest {
            client: self,
            method: method.to_owned(),
            target: url.to_owned(),
            headers: Vec::new(),
            cookies: Vec::new(),
            body: None,
        }
    }
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient").field("settings", &self.settings).finish_non_exhaustive()
    }
}

fn shared() -> &'static HttpClient {
    static SHARED: OnceLock<HttpClient> = OnceLock::new();
    SHARED.get_or_init(HttpClient::new)
}

macro_rules! shared_shorthands {
    ($($name:ident $method:literal),*) => {
        $(
            #[doc = concat!("A `", $method, "` request through the shared client, which has the default settings.")]
            pub fn $name(url: &str) -> ClientRequest<'static> {
                shared().request($method, url)
            }
        )*
    };
}

shared_shorthands!(get "GET", post "POST", put "PUT", patch "PATCH", delete "DELETE", head "HEAD", options "OPTIONS");

pub fn request(method: &str, url: &str) -> ClientRequest<'static> {
    shared().request(method, url)
}

#[must_use = "the request is sent only by .send()"]
pub struct ClientRequest<'a> {
    client: &'a HttpClient,
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    cookies: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

request_builder!(ClientRequest<'_>);

impl ClientRequest<'_> {
    pub fn send(self) -> Result<ClientResponse, ClientError> {
        let ClientRequest { client, mut method, target, mut headers, mut cookies, mut body } = self;
        let settings = client.settings;
        let deadline = settings.timeout.map(|timeout| Instant::now() + timeout);
        let fail = |method: &str, url: &dyn fmt::Display, kind, message| ClientError {
            kind,
            request: format!("{method} {url}"),
            message,
        };

        let mut url =
            Url::parse(&target).map_err(|message| fail(&method, &target, ErrorKind::InvalidRequest, message))?;
        check(&method, &headers, &cookies)
            .map_err(|message| fail(&method, &target, ErrorKind::InvalidRequest, message))?;

        let mut redirects = 0;
        loop {
            let request = request_bytes(&method, &url, &headers, &cookies, body.as_deref());
            let exchange = Exchange {
                request: &request,
                head_only: method == "HEAD",
                retry: matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE"),
                keep_alive: !headers.iter().any(|(name, value)| {
                    name.eq_ignore_ascii_case("connection")
                        && value.split(',').any(|t| t.trim().eq_ignore_ascii_case("close"))
                }),
                settings: &settings,
                deadline,
            };
            let answer = client
                .pool
                .send(&url, &exchange)
                .map_err(|failure| fail(&method, &url, failure.kind, failure.message))?;

            let location = match answer.status {
                301 | 302 | 303 | 307 | 308 if settings.max_redirects > 0 => answer
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("location"))
                    .map(|(_, value)| value.clone()),
                _ => None,
            };
            let Some(location) = location else {
                let exchange::Answer { status, headers, body, .. } = answer;
                return Ok(ClientResponse { method, url: url.to_string(), status, headers, body });
            };

            if redirects == settings.max_redirects {
                let message = format!("more than {redirects} redirects; the next one goes to {location}");
                return Err(fail(&method, &url, ErrorKind::TooManyRedirects, message));
            }
            redirects += 1;
            let next = url.join(&location).map_err(|message| {
                let message = format!("cannot follow the redirect to {location:?}: {message}");
                fail(&method, &url, ErrorKind::InvalidResponse, message)
            })?;

            if answer.status == 303 && method != "HEAD" || matches!(answer.status, 301 | 302) && method == "POST" {
                method = "GET".to_owned();
                body = None;
                headers.retain(|(name, _)| !is_one_of(name, &["content-type", "content-length", "transfer-encoding"]));
            }
            if (next.host.as_str(), next.port) != (url.host.as_str(), url.port) {
                headers.retain(|(name, _)| !is_one_of(name, &["authorization", "cookie", "host"]));
                cookies.clear();
            }
            url = next;
        }
    }
}

fn is_one_of(name: &str, names: &[&str]) -> bool {
    names.iter().any(|n| name.eq_ignore_ascii_case(n))
}

fn check(method: &str, headers: &[(String, String)], cookies: &[(String, String)]) -> Result<(), String> {
    if !http::is_token(method) {
        return Err(format!("{method:?} is not a method"));
    }
    for (name, value) in headers {
        if !http::is_token(name) {
            return Err(format!("{name:?} is not a header name"));
        }
        if value.contains(['\r', '\n', '\0']) {
            return Err(format!("the value of the header {name} has a line break"));
        }
    }
    for (name, value) in cookies {
        if !http::is_token(name) || value.contains(['\r', '\n', '\0', ';']) {
            return Err(format!("the cookie {name:?} has a name or a value that a Cookie header cannot carry"));
        }
    }
    Ok(())
}

fn request_bytes(
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    cookies: &[(String, String)],
    body: Option<&[u8]>,
) -> Vec<u8> {
    let body_len = body.map(<[u8]>::len).or_else(|| matches!(method, "POST" | "PUT" | "PATCH").then_some(0));
    let head = message::request_head(method, &url.target, &url.authority, headers, cookies, body_len);
    let mut bytes = Vec::with_capacity(head.len() + body.map_or(0, <[u8]>::len));
    bytes.extend_from_slice(head.as_bytes());
    bytes.extend_from_slice(body.unwrap_or_default());
    bytes
}

pub struct ClientResponse {
    method: String,
    url: String,
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

response_accessors!(ClientResponse);

impl ClientResponse {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn json(&self) -> Result<json::Value, ClientError> {
        json::parse(&self.text()).map_err(|e| self.json_error(format!("the body is not JSON ({e})")))
    }

    #[cfg(feature = "serde")]
    pub fn json_as<T: serde::de::DeserializeOwned>(&self) -> Result<T, ClientError> {
        serde_json::from_slice(&self.body).map_err(|e| self.json_error(format!("the body does not fit the type ({e})")))
    }

    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    fn json_error(&self, message: String) -> ClientError {
        ClientError {
            kind: ErrorKind::Json,
            request: format!("{} {}", self.method, self.url),
            message: format!("{message}; body: {}", self.excerpt()),
        }
    }
}

impl fmt::Debug for ClientResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientResponse")
            .field("request", &format_args!("{} {}", self.method, self.url))
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body", &self.excerpt())
            .finish()
    }
}

#[derive(Debug)]
pub struct ClientError {
    kind: ErrorKind,
    request: String,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    InvalidRequest,
    Connect,
    Timeout,
    Io,
    InvalidResponse,
    TooLarge,
    TooManyRedirects,
    Json,
}

impl ClientError {
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn is_timeout(&self) -> bool {
        self.kind == ErrorKind::Timeout
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.request, self.message)
    }
}

impl Error for ClientError {}
