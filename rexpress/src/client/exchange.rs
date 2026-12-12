use std::{
    collections::HashMap,
    io::{self, Read, Write},
    mem,
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use super::{ErrorKind, Settings, url::Url};
use crate::http::{self, Version};

const MAX_HEAD_SIZE: usize = 64 * 1024;
const MAX_CHUNK_LINE: usize = 1024;
const MAX_IDLE_PER_HOST: usize = 32;
const DEFAULT_IDLE: Duration = Duration::from_secs(4);
const MAX_IDLE: Duration = Duration::from_secs(600);
const READ_CHUNK: usize = 16 * 1024;

pub(super) struct Exchange<'a> {
    pub request: &'a [u8],
    pub head_only: bool,
    pub retry: bool,
    pub keep_alive: bool,
    pub settings: &'a Settings,
    pub deadline: Option<Instant>,
}

pub(super) struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    keep_for: Option<Duration>,
}

pub(super) struct Failure {
    pub kind: ErrorKind,
    pub message: String,
    stale: bool,
}

impl Failure {
    fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), stale: false }
    }

    fn stale(message: impl Into<String>) -> Self {
        Self { stale: true, ..Self::new(ErrorKind::Io, message) }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidResponse, message)
    }

    fn too_large(settings: &Settings) -> Self {
        Self::new(ErrorKind::TooLarge, format!("the body is over the limit of {} bytes", settings.max_body_size))
    }
}

#[derive(Default)]
pub(super) struct Pool {
    idle: Mutex<HashMap<String, Vec<Idle>>>,
}

struct Idle {
    stream: TcpStream,
    until: Instant,
}

impl Pool {
    pub fn send(&self, url: &Url, exchange: &Exchange<'_>) -> Result<Answer, Failure> {
        let key = format!("{}:{}", url.host, url.port);
        let mut retried = false;
        loop {
            let (mut stream, reused) = match self.take(&key) {
                Some(stream) => (stream, true),
                None => (connect(url, exchange.settings, exchange.deadline)?, false),
            };
            match round_trip(&mut stream, exchange) {
                Ok(answer) => {
                    if let Some(keep_for) = answer.keep_for {
                        self.put(key, stream, keep_for);
                    }
                    return Ok(answer);
                }
                Err(failure) if failure.stale && reused && exchange.retry && !retried => {
                    self.idle.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
                    retried = true;
                }
                Err(failure) => return Err(failure),
            }
        }
    }

    fn take(&self, key: &str) -> Option<TcpStream> {
        loop {
            let idle = {
                let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
                let list = idle.get_mut(key)?;
                let last = list.pop();
                if list.is_empty() {
                    idle.remove(key);
                }
                last?
            };
            if idle.until > Instant::now() && is_open(&idle.stream) {
                return Some(idle.stream);
            }
        }
    }

    fn put(&self, key: String, stream: TcpStream, keep_for: Duration) {
        let now = Instant::now();
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        let list = idle.entry(key).or_default();
        list.retain(|conn| conn.until > now);
        if list.len() >= MAX_IDLE_PER_HOST {
            list.remove(0);
        }
        list.push(Idle { stream, until: now + keep_for });
    }
}

fn is_open(stream: &TcpStream) -> bool {
    let mut byte = [0; 1];
    let open = stream.set_nonblocking(true).is_ok()
        && matches!(stream.peek(&mut byte), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
    stream.set_nonblocking(false).is_ok() && open
}

fn connect(url: &Url, settings: &Settings, deadline: Option<Instant>) -> Result<TcpStream, Failure> {
    let addrs: Vec<SocketAddr> = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|e| Failure::new(ErrorKind::Connect, format!("cannot find the host {}: {e}", url.host)))?
        .collect();

    let mut failure = Failure::new(ErrorKind::Connect, format!("the host {} has no address", url.host));
    for addr in addrs {
        let limit = Wait::Connect.limit(settings, deadline)?;
        match TcpStream::connect_timeout(&addr, limit.duration) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(e) if is_timeout(&e) => failure = limit.expired(settings),
            Err(e) => failure = Failure::new(ErrorKind::Connect, format!("cannot connect to {addr}: {e}")),
        }
    }
    Err(failure)
}

fn round_trip(stream: &mut TcpStream, exchange: &Exchange<'_>) -> Result<Answer, Failure> {
    let Exchange { request, settings, deadline, .. } = *exchange;
    let mut sent = 0;
    while sent < request.len() {
        let limit = Wait::Send.limit(settings, deadline)?;
        stream.set_write_timeout(Some(limit.duration)).map_err(|e| Failure::stale(e.to_string()))?;
        match stream.write(&request[sent..]) {
            Ok(0) => return Err(Failure::stale("the server closed the connection while the request was sent")),
            Ok(n) => sent += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if is_timeout(&e) => return Err(limit.expired(settings)),
            Err(e) => return Err(Failure::stale(format!("cannot send the request: {e}"))),
        }
    }

    let mut reader = Reader { stream, buf: Vec::new(), settings, deadline, received: false };
    reader.answer(exchange.head_only, exchange.keep_alive)
}

#[derive(Clone, Copy)]
enum Wait {
    Connect,
    Send,
    Read,
}

struct Limit {
    wait: Wait,
    duration: Duration,
    whole_request: bool,
}

impl Wait {
    fn limit(self, settings: &Settings, deadline: Option<Instant>) -> Result<Limit, Failure> {
        let own = match self {
            Wait::Connect => settings.connect_timeout,
            Wait::Send | Wait::Read => settings.read_timeout,
        };
        let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
        let limit = match left {
            Some(left) if left < own => Limit { wait: self, duration: left, whole_request: true },
            _ => Limit { wait: self, duration: own, whole_request: false },
        };
        if limit.duration.is_zero() {
            return Err(limit.expired(settings));
        }
        Ok(limit)
    }
}

impl Limit {
    fn expired(&self, settings: &Settings) -> Failure {
        let message = match (self.whole_request, settings.timeout, self.wait) {
            (true, Some(timeout), _) => format!("the request took longer than its timeout of {timeout:?}"),
            (_, _, Wait::Connect) => format!("no connection within {:?}", self.duration),
            (_, _, Wait::Send) => format!("the server took none of the request for {:?}", self.duration),
            (_, _, Wait::Read) => format!("the server sent nothing for {:?}", self.duration),
        };
        Failure::new(ErrorKind::Timeout, message)
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

struct Head {
    version: Version,
    status: u16,
    headers: Vec<(String, String)>,
}

enum Framing {
    None,
    Length(usize),
    Chunked,
    UntilClose,
}

struct Reader<'a> {
    stream: &'a mut TcpStream,
    buf: Vec<u8>,
    settings: &'a Settings,
    deadline: Option<Instant>,
    received: bool,
}

impl Reader<'_> {
    fn answer(&mut self, head_only: bool, keep_alive: bool) -> Result<Answer, Failure> {
        let head = loop {
            let head = self.head()?;
            if !(100..200).contains(&head.status) || head.status == 101 {
                break head;
            }
        };

        let framing = framing(&head, head_only).map_err(Failure::invalid)?;
        let body = match framing {
            Framing::None => Vec::new(),
            Framing::Length(len) => self.exact(len)?,
            Framing::Chunked => self.chunked()?,
            Framing::UntilClose => self.until_close()?,
        };

        let reusable = keep_alive
            && persistent(&head)
            && head.status != 101
            && !matches!(framing, Framing::UntilClose)
            && self.buf.is_empty();
        let keep_for = if reusable { idle_time(&head.headers) } else { None };
        Ok(Answer { status: head.status, headers: head.headers, body, keep_for })
    }

    fn fill(&mut self) -> Result<bool, Failure> {
        let limit = Wait::Read.limit(self.settings, self.deadline)?;
        self.stream.set_read_timeout(Some(limit.duration)).map_err(|e| self.broken(&e))?;
        let start = self.buf.len();
        self.buf.resize(start + READ_CHUNK, 0);
        let read = loop {
            match self.stream.read(&mut self.buf[start..]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                read => break read,
            }
        };
        match read {
            Ok(n) => {
                self.buf.truncate(start + n);
                self.received |= n > 0;
                Ok(n > 0)
            }
            Err(e) => {
                self.buf.truncate(start);
                Err(if is_timeout(&e) { limit.expired(self.settings) } else { self.broken(&e) })
            }
        }
    }

    fn broken(&self, error: &io::Error) -> Failure {
        let message = format!("the connection broke: {error}");
        if self.received { Failure::new(ErrorKind::Io, message) } else { Failure::stale(message) }
    }

    fn head(&mut self) -> Result<Head, Failure> {
        let mut scanned = 0;
        let end = loop {
            if let Some(i) = http::find(&self.buf[scanned..], b"\r\n\r\n") {
                break scanned + i;
            }
            if self.buf.len() > MAX_HEAD_SIZE {
                break self.buf.len();
            }
            scanned = self.buf.len().saturating_sub(3);
            if !self.fill()? {
                return Err(if self.received {
                    Failure::invalid("the answer ends inside its head")
                } else {
                    Failure::stale("the server closed the connection without an answer")
                });
            }
        };
        if end > MAX_HEAD_SIZE {
            let message = format!("the head of the answer is over {} KiB", MAX_HEAD_SIZE / 1024);
            return Err(Failure::new(ErrorKind::TooLarge, message));
        }
        let head = parse_head(&self.buf[..end]).map_err(Failure::invalid)?;
        self.buf.drain(..end + 4);
        Ok(head)
    }

    fn exact(&mut self, len: usize) -> Result<Vec<u8>, Failure> {
        if len > self.settings.max_body_size {
            return Err(Failure::too_large(self.settings));
        }
        self.buf.reserve(len.saturating_sub(self.buf.len()));
        while self.buf.len() < len {
            if !self.fill()? {
                let message = format!("the answer ends after {} of the {len} bytes of its body", self.buf.len());
                return Err(Failure::invalid(message));
            }
        }
        let rest = self.buf.split_off(len);
        Ok(mem::replace(&mut self.buf, rest))
    }

    fn chunked(&mut self) -> Result<Vec<u8>, Failure> {
        let mut body = Vec::new();
        loop {
            let line = self.line()?;
            let size = self.buf[..line].split(|&b| b == b';').next().unwrap_or_default().trim_ascii();
            let size = http::parse_hex(size).ok_or_else(|| Failure::invalid("a chunk of the body has a bad size"))?;
            self.buf.drain(..line + 2);
            if size == 0 {
                break;
            }
            if body.len() + size > self.settings.max_body_size {
                return Err(Failure::too_large(self.settings));
            }
            while self.buf.len() < size + 2 {
                if !self.fill()? {
                    return Err(Failure::invalid("the answer ends inside its chunked body"));
                }
            }
            if &self.buf[size..size + 2] != b"\r\n" {
                return Err(Failure::invalid("a chunk of the body does not end where its size says"));
            }
            body.extend_from_slice(&self.buf[..size]);
            self.buf.drain(..size + 2);
        }

        let mut trailer = 0;
        loop {
            let line = self.line()?;
            self.buf.drain(..line + 2);
            trailer += line + 2;
            if line == 0 {
                return Ok(body);
            }
            if trailer > MAX_HEAD_SIZE {
                let message = format!("the trailer of the answer is over {} KiB", MAX_HEAD_SIZE / 1024);
                return Err(Failure::new(ErrorKind::TooLarge, message));
            }
        }
    }

    fn line(&mut self) -> Result<usize, Failure> {
        let mut scanned = 0;
        loop {
            if let Some(i) = http::find(&self.buf[scanned..], b"\r\n") {
                return Ok(scanned + i);
            }
            if self.buf.len() > MAX_CHUNK_LINE {
                return Err(Failure::invalid("a line of the chunked body is too long"));
            }
            scanned = self.buf.len().saturating_sub(1);
            if !self.fill()? {
                return Err(Failure::invalid("the answer ends inside its chunked body"));
            }
        }
    }

    fn until_close(&mut self) -> Result<Vec<u8>, Failure> {
        loop {
            if self.buf.len() > self.settings.max_body_size {
                return Err(Failure::too_large(self.settings));
            }
            if !self.fill()? {
                return Ok(mem::take(&mut self.buf));
            }
        }
    }
}

fn parse_head(bytes: &[u8]) -> Result<Head, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let bad_status = || {
        let start: String = status_line.chars().take(60).collect();
        format!("the answer does not start with an HTTP/1.1 status line: {start:?}")
    };

    let (version, rest) = status_line.split_once(' ').ok_or_else(bad_status)?;
    let version = match version {
        "HTTP/1.1" => Version::Http11,
        "HTTP/1.0" => Version::Http10,
        _ => return Err(bad_status()),
    };
    let status = rest
        .get(..3)
        .filter(|code| code.bytes().all(|b| b.is_ascii_digit()) && (rest.len() == 3 || rest[3..].starts_with(' ')))
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|status| *status >= 100)
        .ok_or_else(bad_status)?;

    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        if !http::is_token(name) {
            let start: String = line.chars().take(60).collect();
            return Err(format!("the answer has a malformed header line: {start:?}"));
        }
        headers.push((name.to_owned(), value.trim_matches([' ', '\t']).to_owned()));
    }
    Ok(Head { version, status, headers })
}

fn framing(head: &Head, head_only: bool) -> Result<Framing, String> {
    if head_only || !http::has_body(head.status) {
        return Ok(Framing::None);
    }
    if let Some(coding) = joined(&head.headers, "transfer-encoding") {
        return if coding.eq_ignore_ascii_case("chunked") {
            Ok(Framing::Chunked)
        } else {
            Err(format!("the transfer coding {coding:?} is not supported"))
        };
    }
    match joined(&head.headers, "content-length") {
        Some(length) => http::parse_content_length(&length)
            .map(Framing::Length)
            .map_err(|_| format!("{length:?} is not a length of the body")),
        None => Ok(Framing::UntilClose),
    }
}

fn joined(headers: &[(String, String)], name: &str) -> Option<String> {
    let values: Vec<&str> =
        headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str()).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

fn persistent(head: &Head) -> bool {
    let connection = joined(&head.headers, "connection").unwrap_or_default();
    let says = |token: &str| connection.split(',').any(|t| t.trim().eq_ignore_ascii_case(token));
    match head.version {
        Version::Http11 => !says("close"),
        Version::Http10 => says("keep-alive"),
    }
}

fn idle_time(headers: &[(String, String)]) -> Option<Duration> {
    let advertised = joined(headers, "keep-alive").and_then(|value| {
        value.split(',').find_map(|part| {
            let (key, secs) = part.split_once('=')?;
            if key.trim().eq_ignore_ascii_case("timeout") { secs.trim().parse::<u64>().ok() } else { None }
        })
    });
    match advertised {
        None => Some(DEFAULT_IDLE),
        Some(0 | 1) => None,
        Some(secs) => Some(Duration::from_secs(secs - 1).min(MAX_IDLE)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(text: &str) -> Result<Head, String> {
        parse_head(text.as_bytes())
    }

    #[test]
    fn status_lines_and_headers_are_parsed() {
        let h =
            head("HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2").unwrap();
        assert_eq!((h.version, h.status), (Version::Http11, 404));
        assert_eq!(h.headers[0], ("Content-Type".to_owned(), "text/plain".to_owned()));
        assert_eq!(h.headers.len(), 3);
        assert_eq!(head("HTTP/1.0 204").unwrap().status, 204);
        assert_eq!(head("HTTP/1.1 200 \r\nX:  padded \t").unwrap().headers[0].1, "padded");

        for bad in ["HTTP/2 200 OK", "HTTP/1.1 20 OK", "HTTP/1.1 2000", "HTTP/1.1 099 x", "ICY 200 OK", ""] {
            assert!(head(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            head("HTTP/1.1 200 OK\r\nX: a\r\n folded").err().as_deref(),
            Some("the answer has a malformed header line: \" folded\"")
        );
    }

    #[test]
    fn the_body_length_comes_from_the_head() {
        let framing_of = |text: &str, head_only| framing(&head(text).unwrap(), head_only);
        assert!(matches!(framing_of("HTTP/1.1 200 OK\r\nContent-Length: 5", false), Ok(Framing::Length(5))));
        assert!(matches!(framing_of("HTTP/1.1 200 OK\r\nContent-Length: 5", true), Ok(Framing::None)));
        assert!(matches!(framing_of("HTTP/1.1 304 Not Modified\r\nContent-Length: 5", false), Ok(Framing::None)));
        assert!(matches!(framing_of("HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked", false), Ok(Framing::Chunked)));
        assert!(matches!(framing_of("HTTP/1.1 200 OK", false), Ok(Framing::UntilClose)));
        assert!(matches!(
            framing_of("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5", false),
            Ok(Framing::Length(5))
        ));
        assert!(framing_of("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6", false).is_err());
        assert!(framing_of("HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked", false).is_err());
    }

    #[test]
    fn idle_connections_wait_less_than_the_server_keeps_them() {
        let headers = |value: &str| vec![("Keep-Alive".to_owned(), value.to_owned())];
        assert_eq!(idle_time(&[]), Some(DEFAULT_IDLE));
        assert_eq!(idle_time(&headers("timeout=5")), Some(Duration::from_secs(4)));
        assert_eq!(idle_time(&headers("max=100, Timeout = 30")), Some(Duration::from_secs(29)));
        assert_eq!(idle_time(&headers("timeout=1")), None);
        assert_eq!(idle_time(&headers("timeout=99999")), Some(MAX_IDLE));

        let close = head("HTTP/1.1 200 OK\r\nConnection: close").unwrap();
        let old = head("HTTP/1.0 200 OK").unwrap();
        let old_kept = head("HTTP/1.0 200 OK\r\nConnection: Keep-Alive").unwrap();
        assert_eq!((persistent(&close), persistent(&old), persistent(&old_kept)), (false, false, true));
    }
}
