use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt,
    io::{Read, Seek, SeekFrom},
    mem,
    path::Path,
    time::SystemTime,
};

use crate::{
    BodyReader, HttpServer,
    http::{self, Body, Parse, RequestParser, Response},
    json,
    message::{self, method_shorthands, request_builder, response_accessors},
    middleware::digest_auth,
    server::Pipeline,
};

type CookieJar = BTreeMap<String, String>;

const MULTIPART_BOUNDARY: &str = "rexpress-test-client-boundary-5f0c9a17";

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

    method_shorthands!(path -> TestRequest<'_>);

    pub fn request(&self, method: &str, path: &str) -> TestRequest<'_> {
        TestRequest::new(self, None, method, path)
    }
}

pub struct TestAgent<'a> {
    client: &'a TestClient,
    cookies: RefCell<CookieJar>,
}

impl TestAgent<'_> {
    method_shorthands!(path -> TestRequest<'_>);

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
    digest: Option<(String, String)>,
}

request_builder!(TestRequest<'_>);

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
            digest: None,
        }
    }

    pub fn digest_auth(mut self, user: &str, password: &str) -> Self {
        self.digest = Some((user.to_owned(), password.to_owned()));
        self
    }

    pub fn field(self, name: &str, value: &str) -> Self {
        let head = format!("Content-Disposition: form-data; name=\"{}\"", form_data_escape(name));
        self.part(&head, value.as_bytes())
    }

    pub fn attach(self, name: &str, file_name: &str, bytes: impl AsRef<[u8]>) -> Self {
        let head = format!(
            "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}",
            form_data_escape(name),
            form_data_escape(file_name),
            http::mime_type(Path::new(file_name))
        );
        self.part(&head, bytes.as_ref())
    }

    fn part(mut self, head: &str, content: &[u8]) -> Self {
        let end = format!("--{MULTIPART_BOUNDARY}--\r\n");
        let mut body = self.body.take().filter(|body| body.ends_with(end.as_bytes())).unwrap_or_default();
        body.truncate(body.len().saturating_sub(end.len()));
        body.extend_from_slice(format!("--{MULTIPART_BOUNDARY}\r\n{head}\r\n\r\n").as_bytes());
        body.extend_from_slice(content);
        body.extend_from_slice(format!("\r\n{end}").as_bytes());
        let content_type = format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}");
        self.default_header("Content-Type", &content_type).body(body)
    }

    pub fn send(mut self) -> TestResponse {
        let response = self.exchange();
        let Some((user, password)) = self.digest.take() else {
            return response;
        };
        let challenge = response.header("www-authenticate").filter(|_| response.status() == 401);
        let signed = challenge
            .and_then(|challenge| digest_auth::authorization(challenge, &self.method, &self.target, &user, &password));
        match signed {
            Some(authorization) => self.header("Authorization", &authorization).exchange(),
            None => response,
        }
    }

    fn exchange(&self) -> TestResponse {
        let request_line = format!("{} {}", self.method, self.target);
        let raw = self.raw();
        let pipeline = &self.client.pipeline;

        let streams = |request: &_| pipeline.streams(request);
        let parsed = RequestParser::default().advance_with(&raw, streams, |request| pipeline.max_body_size(request));
        let (response, head_only) = match parsed {
            Parse::Complete(request, _) => {
                let head_only = request.method == "HEAD";
                (pipeline.dispatch(request), head_only)
            }
            Parse::Head(..) => {
                let Parse::Complete(mut request, _) =
                    RequestParser::default().advance_with(&raw, |_| false, |_| usize::MAX)
                else {
                    panic!("{request_line}: the request ends early; check its Content-Length or Transfer-Encoding")
                };
                let body = mem::take(&mut request.body);
                request.stream = Some(BodyReader::memory(body, pipeline.max_body_size(&request)));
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

    fn raw(&self) -> Vec<u8> {
        let mut cookies = self.jar.map(|jar| jar.borrow().clone()).unwrap_or_default();
        cookies.extend(self.cookies.iter().cloned());
        let cookies: Vec<(String, String)> = cookies.into_iter().collect();

        let body_len = self.body.as_ref().map(Vec::len);
        let head = message::request_head(&self.method, &self.target, "localhost", &self.headers, &cookies, body_len);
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

response_accessors!(TestResponse);

impl TestResponse {
    fn new(request_line: String, response: Response, head_only: bool) -> Self {
        let Response { status, content_type, headers: app_headers, body, .. } = response;
        let has_body = http::has_body(status);

        let mut headers = Vec::with_capacity(app_headers.len() + 1);
        if let (Some(content_type), true) = (content_type, has_body) {
            headers.push(("Content-Type".to_owned(), content_type));
        }
        headers.extend(
            app_headers
                .into_iter()
                .filter(|(name, value)| http::header_is_safe(name, value) && !http::is_managed_header(name)),
        );

        let body = if has_body && !head_only { read_body(body, &request_line) } else { Vec::new() };
        Self { request_line, status, headers, body }
    }

    #[track_caller]
    pub fn json(&self) -> json::Value {
        json::parse(&self.text())
            .unwrap_or_else(|e| panic!("{}: the body is not JSON ({e})\nbody: {}", self.request_line, self.excerpt()))
    }

    #[cfg(feature = "serde")]
    #[track_caller]
    pub fn json_as<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!("{}: the body does not fit the type ({e})\nbody: {}", self.request_line, self.excerpt())
        })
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

fn form_data_escape(text: &str) -> String {
    text.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A")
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
