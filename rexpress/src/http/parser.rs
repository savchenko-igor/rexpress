use std::{
    mem,
    net::{IpAddr, Ipv4Addr},
    sync::OnceLock,
};

use super::{
    Locals, path,
    request::{Params, Request, Version},
};
use crate::session::CookieUpdate;

pub const MAX_HEADER_SIZE: usize = 8 * 1024;

const MAX_CHUNK_LINE: usize = 1024;

const MAX_LEADING_CRLF: usize = 4;

pub enum Parse {
    Incomplete,
    ExpectContinue,
    Complete(Request, usize),
    Head(Head, usize),
    Error(u16),
}

pub struct RequestParser {
    state: State,
}

enum State {
    Head {
        scanned: usize,
    },
    Body {
        request: Request,
        start: usize,
        len: usize,
        send_continue: bool,
        max_body: usize,
    },
    Chunked {
        request: Request,
        pos: usize,
        body: Vec<u8>,
        trailers_from: Option<usize>,
        send_continue: bool,
        max_body: usize,
    },
}

impl Default for RequestParser {
    fn default() -> Self {
        Self { state: State::Head { scanned: 0 } }
    }
}

impl RequestParser {
    pub fn in_head(&self) -> bool {
        matches!(self.state, State::Head { .. })
    }

    pub fn body_limit(&self) -> Option<usize> {
        match self.state {
            State::Head { .. } => None,
            State::Body { max_body, .. } | State::Chunked { max_body, .. } => Some(max_body),
        }
    }

    #[cfg(test)]
    pub fn advance(&mut self, buf: &[u8], max_body: usize) -> Parse {
        self.advance_with(buf, |_| false, |_| max_body)
    }

    pub fn advance_with(
        &mut self,
        buf: &[u8],
        streams: impl Fn(&Request) -> bool,
        limit_for: impl Fn(&Request) -> usize,
    ) -> Parse {
        loop {
            match &mut self.state {
                State::Head { scanned } => {
                    let lead = leading_crlfs(buf);
                    let from = scanned.saturating_sub(3).max(lead);
                    let Some(rel) = find(&buf[from..], b"\r\n\r\n") else {
                        *scanned = buf.len();
                        return if buf.len() - lead > MAX_HEADER_SIZE {
                            Parse::Error(431)
                        } else {
                            Parse::Incomplete
                        };
                    };
                    let head_end = from + rel;
                    if head_end - lead > MAX_HEADER_SIZE {
                        return Parse::Error(431);
                    }

                    let head = match parse_head(&buf[lead..head_end]) {
                        Ok(head) => head,
                        Err(status) => return Parse::Error(status),
                    };
                    let start = head_end + 4;
                    if streams(&head.request) {
                        *self = Self::default();
                        return Parse::Head(head, start);
                    }

                    match head.framing {
                        BodyFraming::None => {
                            *self = Self::default();
                            return Parse::Complete(head.request, start);
                        }
                        BodyFraming::Length(len) => {
                            let max_body = limit_for(&head.request);
                            if len > max_body {
                                return Parse::Error(413);
                            }
                            self.state = State::Body {
                                request: head.request,
                                start,
                                len,
                                send_continue: head.expect_continue,
                                max_body,
                            };
                        }
                        BodyFraming::Chunked => {
                            let max_body = limit_for(&head.request);
                            self.state = State::Chunked {
                                request: head.request,
                                pos: start,
                                body: Vec::new(),
                                trailers_from: None,
                                send_continue: head.expect_continue,
                                max_body,
                            };
                        }
                    }
                }

                State::Body { start, len, send_continue, .. } => {
                    let end = *start + *len;
                    if buf.len() < end {
                        return if mem::take(send_continue) {
                            Parse::ExpectContinue
                        } else {
                            Parse::Incomplete
                        };
                    }
                    let State::Body { mut request, start, .. } = self.take_state() else {
                        unreachable!()
                    };
                    request.body = buf[start..end].to_vec();
                    return Parse::Complete(request, end);
                }

                State::Chunked { pos, body, trailers_from, send_continue, max_body, .. } => {
                    match decode_chunks(buf, pos, body, trailers_from, *max_body) {
                        Step::NeedMore => {
                            return if mem::take(send_continue) {
                                Parse::ExpectContinue
                            } else {
                                Parse::Incomplete
                            };
                        }
                        Step::Error(status) => return Parse::Error(status),
                        Step::Done(end) => {
                            let State::Chunked { mut request, body, .. } = self.take_state() else {
                                unreachable!()
                            };
                            request.body = body;
                            return Parse::Complete(request, end);
                        }
                    }
                }
            }
        }
    }

    fn take_state(&mut self) -> State {
        mem::replace(&mut self.state, State::Head { scanned: 0 })
    }
}

pub enum BodyFraming {
    None,
    Length(usize),
    Chunked,
}

pub struct Head {
    pub request: Request,
    pub framing: BodyFraming,
    pub expect_continue: bool,
}

fn parse_head(head: &[u8]) -> Result<Head, u16> {
    let head = std::str::from_utf8(head).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");

    let mut parts = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(400);
    };

    if !is_token(method) {
        return Err(400);
    }
    let version = match version {
        "HTTP/1.1" => Version::Http11,
        "HTTP/1.0" => Version::Http10,
        v if is_http_version(v) => return Err(505),
        _ => return Err(400),
    };
    let (path, query, original_url) = parse_target(method, target)?;

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with([' ', '\t']) {
            return Err(400);
        }
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        if !is_token(name) {
            return Err(400);
        }
        let value = value.trim_matches([' ', '\t']);
        if value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            return Err(400);
        }

        let name = name.to_ascii_lowercase();
        match headers.iter_mut().find(|(n, _)| *n == name) {
            None => headers.push((name, value.to_owned())),
            Some((name, existing)) => {
                let separator = match name.as_str() {
                    "host" => return Err(400),
                    "cookie" => "; ",
                    _ => ", ",
                };
                existing.push_str(separator);
                existing.push_str(value);
            }
        }
    }
    let get = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str());

    if version == Version::Http11 && get("host").is_none() {
        return Err(400);
    }

    let content_length = match get("content-length") {
        None => None,
        Some(value) => Some(parse_content_length(value)?),
    };

    let framing = match (get("transfer-encoding"), content_length) {
        (Some(_), Some(_)) => return Err(400),
        (Some(encoding), None) => {
            if version == Version::Http10 {
                return Err(400);
            }
            let codings: Vec<String> = encoding
                .split(',')
                .map(|c| c.trim().to_ascii_lowercase())
                .collect();
            if codings.last().map(String::as_str) != Some("chunked") {
                return Err(400);
            }
            if codings.len() > 1 {
                return Err(501);
            }
            BodyFraming::Chunked
        }
        (None, Some(0) | None) => BodyFraming::None,
        (None, Some(len)) => BodyFraming::Length(len),
    };

    let expect_continue = match get("expect") {
        None => false,
        Some(value) if value.eq_ignore_ascii_case("100-continue") => {
            version == Version::Http11 && !matches!(framing, BodyFraming::None)
        }
        Some(_) => return Err(417),
    };

    let request = Request {
        method: method.to_owned(),
        path,
        query,
        original_url,
        version,
        headers,
        body: Vec::new(),
        stream: None,
        params: Params::default(),
        locals: Locals::default(),
        state: None,
        sessions: None,
        session: None,
        session_loaded: false,
        cookie_update: CookieUpdate::Keep,
        worker: 0,
        cookies: OnceLock::new(),
        ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        via_proxy: false,
    };
    Ok(Head { request, framing, expect_continue })
}

fn parse_target(method: &str, target: &str) -> Result<(String, String, String), u16> {
    if target.is_empty() || target.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(400);
    }
    if target == "*" {
        return if method == "OPTIONS" { Ok(("*".to_owned(), String::new(), "*".to_owned())) } else { Err(400) };
    }

    let origin_form = if target.starts_with('/') {
        target.to_owned()
    } else {
        let lower = target.to_ascii_lowercase();
        let rest = if lower.starts_with("http://") {
            &target[7..]
        } else if lower.starts_with("https://") {
            &target[8..]
        } else {
            return Err(400);
        };
        match rest.find(['/', '?']) {
            Some(i) if rest[i..].starts_with('/') => rest[i..].to_owned(),
            Some(i) => format!("/{}", &rest[i..]),
            None => "/".to_owned(),
        }
    };

    let (raw_path, query) = origin_form
        .split_once('?')
        .unwrap_or((&origin_form, ""));
    let path = path::normalize(raw_path).ok_or(400_u16)?;
    let query = query.to_owned();
    Ok((path, query, origin_form))
}

pub(crate) fn parse_content_length(value: &str) -> Result<usize, u16> {
    let mut result = None;
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(400);
        }
        let n: usize = part.parse().map_err(|_| 400u16)?;
        if result.is_some_and(|prev| prev != n) {
            return Err(400);
        }
        result = Some(n);
    }
    result.ok_or(400)
}

enum Step {
    NeedMore,
    Done(usize),
    Error(u16),
}

fn decode_chunks(
    buf: &[u8],
    pos: &mut usize,
    body: &mut Vec<u8>,
    trailers_from: &mut Option<usize>,
    max_body: usize,
) -> Step {
    if trailers_from.is_none() {
        loop {
            let Some(line_len) = find(&buf[*pos..], b"\r\n") else {
                return if buf.len() - *pos > MAX_CHUNK_LINE { Step::Error(400) } else { Step::NeedMore };
            };
            if line_len > MAX_CHUNK_LINE {
                return Step::Error(400);
            }

            let line = &buf[*pos..*pos + line_len];
            let size_hex = line.split(|&b| b == b';').next().unwrap_or(b"");
            let Some(size) = parse_hex(size_hex.trim_ascii()) else {
                return Step::Error(400);
            };

            if size == 0 {
                *pos += line_len + 2;
                *trailers_from = Some(*pos);
                break;
            }
            if body.len() + size > max_body {
                return Step::Error(413);
            }

            let data_start = *pos + line_len + 2;
            if buf.len() < data_start + size + 2 {
                return Step::NeedMore;
            }
            if &buf[data_start + size..data_start + size + 2] != b"\r\n" {
                return Step::Error(400);
            }
            body.extend_from_slice(&buf[data_start..data_start + size]);
            *pos = data_start + size + 2;
        }
    }

    let start = trailers_from.unwrap_or(*pos);
    loop {
        let Some(line_len) = find(&buf[*pos..], b"\r\n") else {
            return if buf.len() - start > MAX_HEADER_SIZE { Step::Error(431) } else { Step::NeedMore };
        };
        *pos += line_len + 2;
        if line_len == 0 {
            return Step::Done(*pos);
        }
        if *pos - start > MAX_HEADER_SIZE {
            return Step::Error(431);
        }
    }
}

pub(crate) fn parse_hex(digits: &[u8]) -> Option<usize> {
    if digits.is_empty() || digits.len() > 15 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    usize::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

pub(crate) fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
        })
}

fn is_http_version(v: &str) -> bool {
    let b = v.as_bytes();
    b.len() == 8 && v.starts_with("HTTP/") && b[5].is_ascii_digit() && b[6] == b'.' && b[7].is_ascii_digit()
}

fn leading_crlfs(buf: &[u8]) -> usize {
    let mut n = 0;
    while n < MAX_LEADING_CRLF * 2 && buf[n..].starts_with(b"\r\n") {
        n += 2;
    }
    n
}

pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: usize = 1024;

    fn parse_all(raw: &[u8]) -> Parse {
        RequestParser::default().advance(raw, MAX)
    }

    #[test]
    fn paths_are_normalized_or_rejected() {
        let (req, _) = complete(b"GET //a%20b///c/?x=%2F HTTP/1.1\r\nHost: h\r\n\r\n");
        assert_eq!((req.path.as_str(), req.query.as_str()), ("/a b/c/", "x=%2F"));

        for target in ["/a/../b", "/%2e%2e/x", "/a%2Fb", "/a%00", "/%zz", "/%FF"] {
            let raw = format!("GET {target} HTTP/1.1\r\nHost: h\r\n\r\n");
            assert_eq!(error(raw.as_bytes()), 400, "{target}");
        }
    }

    fn complete(raw: &[u8]) -> (Request, usize) {
        match parse_all(raw) {
            Parse::Complete(req, used) => (req, used),
            Parse::Incomplete => panic!("incomplete"),
            Parse::ExpectContinue => panic!("expect continue"),
            Parse::Head(..) => panic!("a streamed head"),
            Parse::Error(code) => panic!("error {code}"),
        }
    }

    fn error(raw: &[u8]) -> u16 {
        match parse_all(raw) {
            Parse::Error(code) => code,
            _ => panic!("expected error for {:?}", String::from_utf8_lossy(raw)),
        }
    }

    fn feed_bytewise(raw: &[u8]) -> (Request, usize) {
        let mut parser = RequestParser::default();
        for cut in 1..=raw.len() {
            match parser.advance(&raw[..cut], MAX) {
                Parse::Complete(req, used) => return (req, used),
                Parse::Incomplete | Parse::ExpectContinue => {}
                Parse::Head(..) => panic!("a streamed head at {cut}"),
                Parse::Error(code) => panic!("error {code} at {cut}"),
            }
        }
        panic!("never completed");
    }

    const CHUNKED: &[u8] = b"POST /x HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n\
        5\r\nHello\r\n7;ext=1\r\n, World\r\nA\r\n!!!!!!!!!!\r\n0\r\nX-Trailer: t\r\n\r\n";

    #[test]
    fn chunked_body() {
        let (req, used) = complete(CHUNKED);
        assert_eq!(req.body, b"Hello, World!!!!!!!!!!");
        assert_eq!(used, CHUNKED.len());
    }

    #[test]
    fn incremental_feeding() {
        let (req, used) = feed_bytewise(CHUNKED);
        assert_eq!((req.body.as_slice(), used), (&b"Hello, World!!!!!!!!!!"[..], CHUNKED.len()));

        let raw = b"POST /y HTTP/1.1\r\nHost: h\r\nContent-Length: 4\r\n\r\nabcd";
        let (req, used) = feed_bytewise(raw);
        assert_eq!((req.body.as_slice(), used), (&b"abcd"[..], raw.len()));
    }

    #[test]
    fn chunked_then_pipelined_request() {
        let mut raw = CHUNKED.to_vec();
        raw.extend_from_slice(b"GET /next HTTP/1.1\r\nHost: h\r\n\r\n");
        let (_, used) = complete(&raw);
        let (next, _) = complete(&raw[used..]);
        assert_eq!(next.path, "/next");
    }

    #[test]
    fn chunked_errors() {
        let head = "POST /x HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n";
        let bad = |body: &str| error(format!("{head}{body}").as_bytes());
        assert_eq!(bad("zz\r\n"), 400);
        assert_eq!(bad("+5\r\nHello\r\n0\r\n\r\n"), 400);
        assert_eq!(bad("5\r\nHelloXX0\r\n\r\n"), 400);
        assert_eq!(bad("fffffffffffffffffff\r\n"), 400);
        assert_eq!(bad("401\r\n"), 413);
        assert_eq!(error(b"POST /x HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"), 501);
        assert_eq!(error(b"POST /x HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked, gzip\r\n\r\n"), 400);
        assert_eq!(
            error(b"POST /x HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n"),
            400
        );
        assert_eq!(error(b"POST /x HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n"), 400);
    }

    #[test]
    fn strict_headers() {
        let (req, _) = complete(b"POST /x HTTP/1.1\r\nHost: h\r\nContent-Length: 3\r\nContent-Length: 3\r\n\r\nabc");
        assert_eq!(req.body, b"abc");
        assert_eq!(error(b"POST /x HTTP/1.1\r\nHost: h\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\nabcd"), 400);
        assert_eq!(error(b"POST /x HTTP/1.1\r\nHost: h\r\nContent-Length: 3, 4\r\n\r\nabcd"), 400);
        assert_eq!(error(b"POST /x HTTP/1.1\r\nHost: h\r\nContent-Length: +3\r\n\r\nabc"), 400);

        assert_eq!(error(b"GET / HTTP/1.1\r\nHost : h\r\n\r\n"), 400);
        assert_eq!(error(b"GET / HTTP/1.1\r\nHost: h\r\nX: a\r\n b\r\n\r\n"), 400);
        assert_eq!(error(b"GET / HTTP/1.1\r\nHost: h\r\nX: a\nb\r\n\r\n"), 400);
        assert_eq!(error(b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"), 400);
        assert_eq!(error(b"GET / HTTP/1.1\r\n\r\n"), 400);
        assert_eq!(error(b"GET  / HTTP/1.1\r\nHost: h\r\n\r\n"), 400);
        assert_eq!(error(b"G(T / HTTP/1.1\r\nHost: h\r\n\r\n"), 400);
        assert_eq!(error(b"GET / HTTP/2.0\r\nHost: h\r\n\r\n"), 505);
        assert_eq!(error(b"GET * HTTP/1.1\r\nHost: h\r\n\r\n"), 400);
        assert_eq!(error(b"GET / HTTP/1.1\r\nHost: h\r\nExpect: magic\r\n\r\n"), 417);

        let (req, _) = complete(b"GET / HTTP/1.0\r\n\r\n");
        assert_eq!(req.version, Version::Http10);
    }

    #[test]
    fn targets_and_header_merging() {
        let (req, _) = complete(b"GET http://example.com/a/b?x=1 HTTP/1.1\r\nHost: h\r\nCookie: a=1\r\nCookie: b=2\r\nAccept: x\r\nAccept: y\r\n\r\n");
        assert_eq!((req.path.as_str(), req.query.as_str()), ("/a/b", "x=1"));
        assert_eq!(req.cookie("b"), Some("2"));
        assert_eq!(req.header("accept"), Some("x, y"));

        assert_eq!(req.original_url(), "/a/b?x=1");
        let names: Vec<&str> = req.headers().map(|(name, _)| name).collect();
        assert_eq!(names, ["host", "cookie", "accept"], "arrival order, repeats joined");

        let (req, _) = complete(b"GET //a%20b//c?q=%41 HTTP/1.1\r\nHost: h\r\n\r\n");
        assert_eq!((req.path.as_str(), req.original_url()), ("/a b/c", "//a%20b//c?q=%41"));

        let (req, _) = complete(b"OPTIONS * HTTP/1.1\r\nHost: h\r\n\r\n");
        assert_eq!((req.path.as_str(), req.original_url()), ("*", "*"));

        let (req, used) = complete(b"\r\n\r\nGET /z HTTP/1.1\r\nHost: h\r\n\r\n");
        assert_eq!((req.path.as_str(), used), ("/z", 32));
    }

    #[test]
    fn expect_continue() {
        let raw = b"POST /x HTTP/1.1\r\nHost: h\r\nExpect: 100-continue\r\nContent-Length: 3\r\n\r\n";
        let mut parser = RequestParser::default();
        assert!(matches!(parser.advance(raw, MAX), Parse::ExpectContinue));
        assert!(matches!(parser.advance(raw, MAX), Parse::Incomplete));
        let mut full = raw.to_vec();
        full.extend_from_slice(b"abc");
        assert!(matches!(parser.advance(&full, MAX), Parse::Complete(_, _)));

        assert_eq!(error(b"POST /x HTTP/1.1\r\nHost: h\r\nExpect: 100-continue\r\nContent-Length: 9999\r\n\r\n"), 413);
    }

    #[test]
    fn the_body_limit_of_a_request_comes_from_its_head() {
        let limit = |req: &Request| if req.path == "/upload" { 8 } else { 4 };
        let raw = b"POST /upload HTTP/1.1\r\nHost: h\r\nContent-Length: 6\r\n\r\nabcdef";
        let mut parser = RequestParser::default();
        assert_eq!(parser.body_limit(), None);
        assert!(matches!(parser.advance_with(&raw[..raw.len() - 1], |_| false, limit), Parse::Incomplete));
        assert_eq!(parser.body_limit(), Some(8));
        let Parse::Complete(req, _) = parser.advance_with(raw, |_| false, limit) else { panic!("not complete") };
        assert_eq!((req.body.as_slice(), parser.body_limit()), (&b"abcdef"[..], None));

        let other = b"POST /other HTTP/1.1\r\nHost: h\r\nContent-Length: 6\r\n\r\nabcdef";
        assert!(matches!(RequestParser::default().advance_with(other, |_| false, limit), Parse::Error(413)));

        let chunked = |path: &str, chunks: &str| {
            let raw = format!("POST {path} HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}0\r\n\r\n");
            match RequestParser::default().advance_with(raw.as_bytes(), |_| false, limit) {
                Parse::Complete(req, _) => Ok(req.body.len()),
                Parse::Error(status) => Err(status),
                _ => panic!("incomplete"),
            }
        };
        assert_eq!(chunked("/upload", "3\r\nabc\r\n5\r\ndefgh\r\n"), Ok(8));
        assert_eq!(chunked("/upload", "3\r\nabc\r\n6\r\ndefghi\r\n"), Err(413));
        assert_eq!(chunked("/other", "3\r\nabc\r\n2\r\nde\r\n"), Err(413));
    }

    #[test]
    fn a_request_without_a_body_needs_no_limit() {
        let mut parser = RequestParser::default();
        let parsed = parser.advance_with(b"GET / HTTP/1.1\r\nHost: h\r\n\r\n", |_| false, |_| unreachable!());
        assert!(matches!(parsed, Parse::Complete(..)));
    }

    #[test]
    fn a_streamed_request_stops_after_its_head() {
        let streams = |req: &Request| req.path.starts_with("/files");
        let raw = b"PUT /files/a HTTP/1.1\r\nHost: h\r\nContent-Length: 9999\r\nExpect: 100-continue\r\n\r\nabc";
        let mut parser = RequestParser::default();
        let Parse::Head(head, used) = parser.advance_with(raw, streams, |_| unreachable!()) else { panic!("no head") };
        assert_eq!((head.request.path.as_str(), used, &raw[used..]), ("/files/a", raw.len() - 3, &b"abc"[..]));
        assert!(matches!(head.framing, BodyFraming::Length(9999)) && head.expect_continue);
        assert!(parser.in_head() && parser.body_limit().is_none());

        let raw = b"GET /files HTTP/1.1\r\nHost: h\r\n\r\nGET /other HTTP/1.1\r\nHost: h\r\n\r\n";
        let Parse::Head(head, used) = parser.advance_with(raw, streams, |_| 0) else { panic!("no head") };
        assert!(matches!(head.framing, BodyFraming::None));
        assert!(matches!(parser.advance_with(&raw[used..], streams, |_| 0), Parse::Complete(..)));
    }

    #[test]
    fn header_too_large() {
        let mut raw = b"GET / HTTP/1.1\r\nHost: h\r\nX: ".to_vec();
        raw.resize(MAX_HEADER_SIZE + 100, b'a');
        assert_eq!(error(&raw), 431);
    }
}
