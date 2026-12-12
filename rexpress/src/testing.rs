use std::{
    borrow::Cow,
    cell::RefCell,
    collections::BTreeMap,
    fmt::{self, Write as _},
    io::{Read, Seek, SeekFrom},
    time::SystemTime,
};

use crate::{
    HttpServer,
    http::{self, Body, Parse, RequestParser, Response, parse_http_date},
    json,
    server::Pipeline,
};

const EXCERPT_CHARS: usize = 300;

type CookieJar = BTreeMap<String, String>;

macro_rules! method_shorthands {
    () => {
        pub fn get(&self, path: &str) -> TestRequest<'_> {
            self.request("GET", path)
        }

        pub fn post(&self, path: &str) -> TestRequest<'_> {
            self.request("POST", path)
        }

        pub fn put(&self, path: &str) -> TestRequest<'_> {
            self.request("PUT", path)
        }

        pub fn patch(&self, path: &str) -> TestRequest<'_> {
            self.request("PATCH", path)
        }

        pub fn delete(&self, path: &str) -> TestRequest<'_> {
            self.request("DELETE", path)
        }

        pub fn head(&self, path: &str) -> TestRequest<'_> {
            self.request("HEAD", path)
        }

        pub fn options(&self, path: &str) -> TestRequest<'_> {
            self.request("OPTIONS", path)
        }
    };
}

pub struct TestClient {
    pipeline: Pipeline,
}

impl TestClient {
    pub fn new(server: HttpServer) -> Self {
        Self { pipeline: server.into_pipeline() }
    }

    pub fn agent(&self) -> TestAgent<'_> {
        TestAgent { client: self, cookies: RefCell::default() }
    }

    method_shorthands!();

    pub fn request(&self, method: &str, path: &str) -> TestRequest<'_> {
        TestRequest::new(self, None, method, path)
    }
}

pub struct TestAgent<'a> {
    client: &'a TestClient,
    cookies: RefCell<CookieJar>,
}

impl TestAgent<'_> {
    method_shorthands!();

    pub fn request(&self, method: &str, path: &str) -> TestRequest<'_> {
        TestRequest::new(self.client, Some(&self.cookies), method, path)
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        self.cookies.borrow().get(name).cloned()
    }
}

#[must_use = "the request is sent only by .send()"]
pub struct TestRequest<'a> {
    client: &'a TestClient,
    jar: Option<&'a RefCell<CookieJar>>,
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    cookies: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl<'a> TestRequest<'a> {
    fn new(client: &'a TestClient, jar: Option<&'a RefCell<CookieJar>>, method: &str, target: &str) -> Self {
        Self {
            client,
            jar,
            method: method.to_owned(),
            target: target.to_owned(),
            headers: Vec::new(),
            cookies: Vec::new(),
            body: None,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn cookie(mut self, name: &str, value: &str) -> Self {
        self.cookies.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn json_text(self, json: impl Into<String>) -> Self {
        self.default_header("Content-Type", "application/json").body(json.into())
    }

    pub fn form<K: AsRef<str>, V: AsRef<str>>(self, fields: impl IntoIterator<Item = (K, V)>) -> Self {
        let body = fields
            .into_iter()
            .map(|(name, value)| format!("{}={}", form_encode(name.as_ref()), form_encode(value.as_ref())))
            .collect::<Vec<_>>()
            .join("&");
        self.default_header("Content-Type", "application/x-www-form-urlencoded").body(body)
    }

    pub fn send(self) -> TestResponse {
        let request_line = format!("{} {}", self.method, self.target);
        let raw = self.raw();
        let pipeline = &self.client.pipeline;

        let (response, head_only) = match RequestParser::default().advance(&raw, pipeline.max_body_size()) {
            Parse::Complete(request, _) => {
                let head_only = request.method == "HEAD";
                (pipeline.dispatch(request), head_only)
            }
            Parse::Error(status) => (Response::with_text(status, http::reason_phrase(status)), false),
            Parse::Incomplete | Parse::ExpectContinue => {
                panic!("{request_line}: the request ends early; check its Content-Length or Transfer-Encoding")
            }
        };

        let response = TestResponse::new(request_line, response, head_only);
        if let Some(jar) = self.jar {
            store_cookies(&mut jar.borrow_mut(), &response);
        }
        response
    }

    fn has_header(&self, name: &str) -> bool {
        self.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
    }

    fn default_header(self, name: &str, value: &str) -> Self {
        if self.has_header(name) { self } else { self.header(name, value) }
    }

    fn raw(&self) -> Vec<u8> {
        let mut head = format!("{} {} HTTP/1.1\r\n", self.method, self.target);
        if !self.has_header("host") {
            head.push_str("Host: localhost\r\n");
        }
        for (name, value) in &self.headers {
            let _ = write!(head, "{name}: {value}\r\n");
        }

        let mut cookies = self.jar.map(|jar| jar.borrow().clone()).unwrap_or_default();
        cookies.extend(self.cookies.iter().cloned());
        if !cookies.is_empty() {
            let pairs: Vec<String> = cookies.iter().map(|(name, value)| format!("{name}={value}")).collect();
            let _ = write!(head, "Cookie: {}\r\n", pairs.join("; "));
        }

        if let Some(body) = &self.body
            && !self.has_header("content-length")
            && !self.has_header("transfer-encoding")
        {
            let _ = write!(head, "Content-Length: {}\r\n", body.len());
        }
        head.push_str("\r\n");

        let mut raw = head.into_bytes();
        raw.extend_from_slice(self.body.as_deref().unwrap_or_default());
        raw
    }
}

pub struct TestResponse {
    request_line: String,
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl TestResponse {
    fn new(request_line: String, response: Response, head_only: bool) -> Self {
        let Response { status, content_type, headers: app_headers, body, .. } = response;
        let has_body = http::has_body(status);

        let mut headers = Vec::with_capacity(app_headers.len() + 1);
        if let (Some(content_type), true) = (content_type, has_body) {
            headers.push(("Content-Type".to_owned(), content_type));
        }
        headers.extend(app_headers.into_iter().filter(|(name, value)| http::header_is_safe(name, value)));

        let body = if has_body && !head_only { read_body(body, &request_line) } else { Vec::new() };
        Self { request_line, status, headers, body }
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value)
    }

    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.set_cookies().find(|cookie| cookie.name == name).map(|cookie| cookie.value)
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    #[track_caller]
    pub fn json(&self) -> json::Value {
        json::parse(&self.text())
            .unwrap_or_else(|e| panic!("{}: the body is not JSON ({e})\nbody: {}", self.request_line, self.excerpt()))
    }

    #[track_caller]
    pub fn expect_status(&self, status: u16) -> &Self {
        if self.status != status {
            panic!(
                "{}: expected status {status}, got {}\nbody: {}",
                self.request_line,
                self.status,
                self.excerpt()
            );
        }
        self
    }

    #[track_caller]
    pub fn expect_header(&self, name: &str, value: &str) -> &Self {
        let actual = self.header(name);
        if actual != Some(value) {
            panic!(
                "{}: expected header {name}: {value}, got {}\nstatus: {}, body: {}",
                self.request_line,
                actual.map_or_else(|| "no such header".to_owned(), |v| format!("{name}: {v}")),
                self.status,
                self.excerpt()
            );
        }
        self
    }

    fn set_cookies(&self) -> impl Iterator<Item = SetCookie<'_>> {
        self.headers()
            .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
            .filter_map(|(_, value)| SetCookie::parse(value))
    }

    fn excerpt(&self) -> String {
        if self.body.is_empty() {
            return "(empty)".to_owned();
        }
        match std::str::from_utf8(&self.body) {
            Ok(text) if text.chars().count() <= EXCERPT_CHARS => text.to_owned(),
            Ok(text) => {
                let start: String = text.chars().take(EXCERPT_CHARS).collect();
                format!("{start}... ({} bytes)", self.body.len())
            }
            Err(_) => format!("({} bytes, not UTF-8)", self.body.len()),
        }
    }
}

impl fmt::Debug for TestResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestResponse")
            .field("request", &self.request_line)
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body", &self.excerpt())
            .finish()
    }
}

fn read_body(body: Body, request_line: &str) -> Vec<u8> {
    match body {
        Body::Empty => Vec::new(),
        Body::Bytes(bytes) => bytes,
        Body::File { mut file, offset, len } => {
            let mut bytes = Vec::new();
            let read = file.seek(SeekFrom::Start(offset)).and_then(|_| file.take(len).read_to_end(&mut bytes));
            if let Err(e) = read {
                panic!("{request_line}: cannot read the file of the response: {e}");
            }
            bytes
        }
        Body::Stream(chunks) => chunks.flatten().collect(),
    }
}

struct SetCookie<'a> {
    name: &'a str,
    value: &'a str,
    max_age: Option<i64>,
    expires: Option<SystemTime>,
}

impl<'a> SetCookie<'a> {
    fn parse(header: &'a str) -> Option<Self> {
        let mut parts = header.split(';');
        let (name, value) = parts.next()?.split_once('=')?;
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let mut cookie = Self { name, value: value.trim(), max_age: None, expires: None };
        for attribute in parts {
            let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
            match key.trim().to_ascii_lowercase().as_str() {
                "max-age" => cookie.max_age = value.trim().parse().ok(),
                "expires" => cookie.expires = parse_http_date(value.trim()),
                _ => {}
            }
        }
        Some(cookie)
    }

    fn removes(&self, now: SystemTime) -> bool {
        match self.max_age {
            Some(secs) => secs <= 0,
            None => self.expires.is_some_and(|at| at <= now),
        }
    }
}

fn store_cookies(jar: &mut CookieJar, response: &TestResponse) {
    let now = SystemTime::now();
    for cookie in response.set_cookies() {
        if cookie.removes(now) {
            jar.remove(cookie.name);
        } else {
            jar.insert(cookie.name.to_owned(), cookie.value.to_owned());
        }
    }
}

fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::http::format_http_date;

    #[test]
    fn set_cookie_attributes_decide_removal() {
        let now = SystemTime::now();
        let kept = SetCookie::parse("SID=abc; Path=/; Max-Age=1800; HttpOnly; SameSite=Lax").unwrap();
        assert_eq!((kept.name, kept.value, kept.removes(now)), ("SID", "abc", false));

        assert!(SetCookie::parse("SID=; Path=/; Max-Age=0").unwrap().removes(now));

        let past = format_http_date(now - Duration::from_secs(60));
        assert!(SetCookie::parse(&format!("theme=dark; Expires={past}")).unwrap().removes(now));

        let future = format_http_date(now + Duration::from_secs(60));
        let cookie = format!("theme=dark; Expires={past}; Max-Age=60");
        assert!(!SetCookie::parse(&cookie).unwrap().removes(now), "Max-Age wins over Expires");
        assert!(!SetCookie::parse(&format!("theme=dark; expires={future}")).unwrap().removes(now));

        assert!(SetCookie::parse("no-equals-sign").is_none());
        assert!(SetCookie::parse("=value").is_none());
    }

    #[test]
    fn form_fields_are_encoded_like_browsers_do() {
        assert_eq!(form_encode("alice smith"), "alice+smith");
        assert_eq!(form_encode("a&b=c/d"), "a%26b%3Dc%2Fd");
        assert_eq!(form_encode("Ж"), "%D0%96");
    }
}
