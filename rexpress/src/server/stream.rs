use std::{
    io::{self, IoSlice, Read, Write},
    iter, mem,
    net::TcpStream,
    ops::Range,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use mio::Token;

use super::{
    Shared,
    connection::ReplyTo,
    signal,
    worker::{self, ConnectionHeader, Framing},
};
use crate::http::{self, BodyFraming, Head, MAX_HEADER_SIZE, Response, Version};

const BUFFER: usize = 64 * 1024;

const MAX_CHUNK_LINE: usize = 1024;

const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";

pub struct BodyReader {
    source: Source,
    limit: usize,
}

enum Source {
    Memory(io::Cursor<Vec<u8>>),
    Socket(Box<Incoming>),
}

struct Incoming {
    link: Arc<Link>,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    reading: Reading,
    continue_due: bool,
    collect_by: Instant,
    collecting: bool,
}

#[derive(Clone, Copy)]
enum Reading {
    Length(u64),
    Chunked(Chunk),
    Done,
    Broken,
}

#[derive(Clone, Copy)]
enum Chunk {
    Size,
    Data(u64),
    DataEnd,
    Trailers(usize),
}

impl BodyReader {
    pub(crate) fn memory(body: Vec<u8>, limit: usize) -> Self {
        Self { source: Source::Memory(io::Cursor::new(body)), limit }
    }

    fn socket(
        link: Arc<Link>,
        leftover: Vec<u8>,
        framing: BodyFraming,
        continue_due: bool,
        limit: usize,
        collect_by: Instant,
    ) -> Self {
        let reading = match framing {
            BodyFraming::None => Reading::Done,
            BodyFraming::Length(len) => Reading::Length(len as u64),
            BodyFraming::Chunked => Reading::Chunked(Chunk::Size),
        };
        if matches!(reading, Reading::Done) {
            link.body_done.store(true, Ordering::Release);
        }
        let end = leftover.len();
        let mut buf = leftover;
        buf.resize(end.max(BUFFER), 0);
        let incoming = Incoming { link, buf, pos: 0, end, reading, continue_due, collect_by, collecting: false };
        Self { source: Source::Socket(Box::new(incoming)), limit }
    }

    pub fn set_idle_timeout(&mut self, timeout: Duration) {
        if let Source::Socket(incoming) = &self.source {
            let _ = incoming.link.socket.set_read_timeout((!timeout.is_zero()).then_some(timeout));
        }
    }

    pub(crate) fn link(&self) -> Option<Arc<Link>> {
        match &self.source {
            Source::Socket(incoming) => Some(Arc::clone(&incoming.link)),
            Source::Memory(_) => None,
        }
    }

    pub(crate) fn collect(mut self, body: &mut Vec<u8>) -> Result<(), u16> {
        match &mut self.source {
            Source::Memory(cursor) if cursor.get_ref().len() > self.limit => Err(413),
            Source::Memory(cursor) => {
                *body = mem::take(cursor.get_mut());
                Ok(())
            }
            Source::Socket(incoming) => incoming.collect(body, self.limit),
        }
    }
}

impl Read for BodyReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match &mut self.source {
            Source::Memory(cursor) => cursor.read(out),
            Source::Socket(incoming) => incoming.read(out),
        }
    }
}

impl Drop for BodyReader {
    fn drop(&mut self) {
        if let Source::Socket(incoming) = &self.source {
            let done = matches!(incoming.reading, Reading::Done);
            let leftover = if done { incoming.buf[incoming.pos..incoming.end].to_vec() } else { Vec::new() };
            *lock(&incoming.link.input) = Some(InputEnd { done, leftover });
        }
    }
}

impl Incoming {
    fn collect(&mut self, body: &mut Vec<u8>, limit: usize) -> Result<(), u16> {
        if matches!(self.reading, Reading::Length(len) if len > limit as u64) {
            return Err(413);
        }
        self.collecting = true;
        let mut piece = [0; 16 * 1024];
        loop {
            match self.read(&mut piece) {
                Ok(0) => return Ok(()),
                Ok(n) if body.len() + n > limit => return Err(413),
                Ok(n) => body.extend_from_slice(&piece[..n]),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(408),
                Err(_) => return Err(400),
            }
        }
    }

    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            match self.reading {
                Reading::Done => return Ok(0),
                Reading::Broken => return Err(io::Error::other("the request body broke off at an earlier read")),
                Reading::Length(left) => {
                    let n = self.data(out, left)?;
                    self.reading = if n as u64 == left { self.done() } else { Reading::Length(left - n as u64) };
                    return Ok(n);
                }
                Reading::Chunked(Chunk::Data(left)) => {
                    let n = self.data(out, left)?;
                    let next = if n as u64 == left { Chunk::DataEnd } else { Chunk::Data(left - n as u64) };
                    self.reading = Reading::Chunked(next);
                    return Ok(n);
                }
                Reading::Chunked(Chunk::Size) => {
                    let line = self.line(MAX_CHUNK_LINE)?;
                    let digits = self.buf[line].split(|&b| b == b';').next().unwrap_or_default().trim_ascii();
                    let Some(size) = http::parse_hex(digits) else {
                        return Err(self.broken("a chunk of the request body has a bad size"));
                    };
                    let next = if size == 0 { Chunk::Trailers(0) } else { Chunk::Data(size as u64) };
                    self.reading = Reading::Chunked(next);
                }
                Reading::Chunked(Chunk::DataEnd) => {
                    self.line(0)?;
                    self.reading = Reading::Chunked(Chunk::Size);
                }
                Reading::Chunked(Chunk::Trailers(seen)) => {
                    let line = self.line(MAX_HEADER_SIZE)?;
                    if line.is_empty() {
                        self.reading = self.done();
                        return Ok(0);
                    }
                    let seen = seen + line.len() + 2;
                    if seen > MAX_HEADER_SIZE {
                        return Err(self.broken("the trailers of the request body are too large"));
                    }
                    self.reading = Reading::Chunked(Chunk::Trailers(seen));
                }
            }
        }
    }

    fn data(&mut self, out: &mut [u8], left: u64) -> io::Result<usize> {
        let want = out.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        if self.pos == self.end {
            if want >= BUFFER {
                self.send_continue()?;
                let deadline = self.deadline();
                return receive(&self.link, deadline, &mut out[..want]).map_err(|e| self.fail(e));
            }
            self.fill()?;
        }
        let n = want.min(self.end - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }

    fn line(&mut self, max: usize) -> io::Result<Range<usize>> {
        loop {
            if let Some(at) = http::find(&self.buf[self.pos..self.end], b"\r\n") {
                if at > max {
                    return Err(self.broken("a line of the chunked request body is too long"));
                }
                let line = self.pos..self.pos + at;
                self.pos += at + 2;
                return Ok(line);
            }
            if self.end - self.pos >= max + 2 {
                return Err(self.broken("a line of the chunked request body is too long"));
            }
            self.fill()?;
        }
    }

    fn fill(&mut self) -> io::Result<()> {
        self.send_continue()?;
        if self.pos == self.end {
            (self.pos, self.end) = (0, 0);
        } else if self.end == self.buf.len() {
            self.buf.copy_within(self.pos..self.end, 0);
            (self.pos, self.end) = (0, self.end - self.pos);
        }
        if self.end == self.buf.len() {
            self.buf.resize(self.buf.len() + BUFFER, 0);
        }
        let deadline = self.deadline();
        let n = receive(&self.link, deadline, &mut self.buf[self.end..]).map_err(|e| self.fail(e))?;
        self.end += n;
        Ok(())
    }

    fn send_continue(&mut self) -> io::Result<()> {
        if mem::take(&mut self.continue_due) {
            self.link.send_continue().map_err(|e| self.fail(e))?;
        }
        Ok(())
    }

    fn deadline(&self) -> Option<Instant> {
        self.collecting.then_some(self.collect_by)
    }

    fn done(&self) -> Reading {
        self.link.body_done.store(true, Ordering::Release);
        Reading::Done
    }

    fn fail(&mut self, error: io::Error) -> io::Error {
        self.reading = Reading::Broken;
        error
    }

    fn broken(&mut self, message: &str) -> io::Error {
        self.fail(io::Error::new(io::ErrorKind::InvalidData, message))
    }
}

fn receive(link: &Link, deadline: Option<Instant>, into: &mut [u8]) -> io::Result<usize> {
    loop {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the request body took too long"));
            }
            link.socket.set_read_timeout(Some(left))?;
        }
        match (&link.socket).read(into) {
            Ok(0) => {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the client closed the connection mid-body"));
            }
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no data from the client for the idle timeout"));
            }
            Err(e) => return Err(e),
        }
    }
}

pub struct BodyWriter {
    sink: Sink,
}

enum Sink {
    Memory(Arc<Mutex<Vec<u8>>>),
    Socket(Arc<Link>),
}

impl BodyWriter {
    pub(crate) fn memory() -> (Self, impl Iterator<Item = Vec<u8>> + Send + 'static) {
        let body = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::clone(&body);
        (Self { sink: Sink::Memory(body) }, iter::once_with(move || mem::take(&mut *lock(&written))))
    }
}

impl Write for BodyWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match &self.sink {
            Sink::Memory(body) => {
                lock(body).extend_from_slice(data);
                Ok(data.len())
            }
            Sink::Socket(link) => link.write(data),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &self.sink {
            Sink::Memory(_) => Ok(()),
            Sink::Socket(link) => link.write(&[]).map(drop),
        }
    }
}

pub(crate) struct Link {
    socket: TcpStream,
    worker: usize,
    keep_alive: bool,
    keep_alive_secs: u64,
    head_only: bool,
    version: Version,
    body_done: AtomicBool,
    out: Mutex<Out>,
    input: Mutex<Option<InputEnd>>,
}

#[derive(Default)]
struct Out {
    started: bool,
    head: Option<PendingHead>,
    head_sent: bool,
    sending: Sending,
    keep: bool,
    finished: bool,
    broken: bool,
}

struct PendingHead {
    status: u16,
    content_type: Option<String>,
    headers: Vec<(String, String)>,
}

#[derive(Clone, Copy, Default)]
enum Sending {
    #[default]
    Nothing,
    Chunked,
    Length(u64),
    UntilClose,
}

struct InputEnd {
    done: bool,
    leftover: Vec<u8>,
}

enum Answered {
    No,
    Reusable,
    Closing,
}

impl Link {
    fn new(socket: TcpStream, worker: usize, reply_to: ReplyTo, keep_alive_secs: u64) -> Self {
        Self {
            socket,
            worker,
            keep_alive: reply_to.keep_alive,
            keep_alive_secs,
            head_only: reply_to.head_only,
            version: reply_to.version,
            body_done: AtomicBool::new(false),
            out: Mutex::default(),
            input: Mutex::default(),
        }
    }

    pub(crate) fn writer(self: &Arc<Self>, response: &Response) -> BodyWriter {
        let mut out = lock(&self.out);
        assert!(!out.started, "res.body_writer() is called once for a response");
        out.started = true;
        out.head = Some(PendingHead {
            status: response.status,
            content_type: response.content_type.clone(),
            headers: response.headers.clone(),
        });
        BodyWriter { sink: Sink::Socket(Arc::clone(self)) }
    }

    pub(crate) fn break_off(&self) {
        let mut out = lock(&self.out);
        if out.started {
            out.broken = true;
        }
    }

    fn send_continue(&self) -> io::Result<()> {
        let out = lock(&self.out);
        if out.head_sent {
            return Ok(());
        }
        write_all(&self.socket, &mut [IoSlice::new(CONTINUE)])
    }

    fn write(&self, data: &[u8]) -> io::Result<usize> {
        let mut out = lock(&self.out);
        if out.finished || out.broken {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the answer is already over"));
        }
        let head = self.take_head(&mut out).unwrap_or_default();
        let size = format!("{:x}\r\n", data.len());
        let mut parts = [IoSlice::new(&head), IoSlice::new(&[]), IoSlice::new(&[]), IoSlice::new(&[])];
        match out.sending {
            Sending::Nothing => {}
            _ if data.is_empty() => {}
            Sending::Chunked => {
                parts[1] = IoSlice::new(size.as_bytes());
                parts[2] = IoSlice::new(data);
                parts[3] = IoSlice::new(b"\r\n");
            }
            Sending::Length(left) if data.len() as u64 > left => {
                out.broken = true;
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "the answer is longer than its Content-Length"));
            }
            Sending::Length(left) => {
                out.sending = Sending::Length(left - data.len() as u64);
                parts[1] = IoSlice::new(data);
            }
            Sending::UntilClose => parts[1] = IoSlice::new(data),
        }
        if let Err(e) = write_all(&self.socket, &mut parts) {
            out.broken = true;
            return Err(e);
        }
        Ok(data.len())
    }

    fn take_head(&self, out: &mut Out) -> Option<Vec<u8>> {
        let PendingHead { status, content_type, headers } = out.head.take()?;
        out.head_sent = true;
        let bodyless = !http::has_body(status);
        let length = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok());
        let framing = match length {
            _ if bodyless => Framing::None,
            Some(len) => Framing::Length(len),
            None if self.version == Version::Http11 => Framing::Chunked,
            None => Framing::UntilClose,
        };
        out.sending = match framing {
            _ if self.head_only => Sending::Nothing,
            Framing::None => Sending::Nothing,
            Framing::Length(len) => Sending::Length(len),
            Framing::Chunked => Sending::Chunked,
            Framing::UntilClose => Sending::UntilClose,
        };
        out.keep = self.keep_alive
            && !matches!(framing, Framing::UntilClose)
            && !worker::closes(&headers)
            && self.body_done.load(Ordering::Acquire)
            && !signal::shutdown_requested();
        let connection =
            if out.keep { ConnectionHeader::KeepAlive(self.keep_alive_secs) } else { ConnectionHeader::Close };
        let date = http::format_http_date(SystemTime::now());
        let content_type = content_type.filter(|_| !bodyless);
        Some(worker::head(status, content_type.as_deref(), &headers, &framing, connection, &date, self.worker))
    }

    fn finish(&self) -> Answered {
        let mut out = lock(&self.out);
        if !out.started {
            return Answered::No;
        }
        if out.broken || out.finished {
            out.finished = true;
            return Answered::Closing;
        }
        out.finished = true;
        let head = self.take_head(&mut out).unwrap_or_default();
        let tail: &[u8] = if matches!(out.sending, Sending::Chunked) { b"0\r\n\r\n" } else { b"" };
        let complete = !matches!(out.sending, Sending::Length(left) if left > 0);
        let sent = write_all(&self.socket, &mut [IoSlice::new(&head), IoSlice::new(tail)]).is_ok();
        if sent && complete && out.keep { Answered::Reusable } else { Answered::Closing }
    }

    fn release(&self) -> io::Result<()> {
        self.socket.set_read_timeout(None)?;
        self.socket.set_write_timeout(None)?;
        self.socket.set_nonblocking(true)
    }
}

fn write_all(mut socket: &TcpStream, mut parts: &mut [IoSlice<'_>]) -> io::Result<()> {
    IoSlice::advance_slices(&mut parts, 0);
    while !parts.is_empty() {
        match socket.write_vectored(parts) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => IoSlice::advance_slices(&mut parts, n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "the client took no data for the write timeout"));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Lent {
    pub token: Token,
    pub worker: usize,
    pub socket: TcpStream,
    pub head: Head,
    pub leftover: Vec<u8>,
    pub reply_to: ReplyTo,
    pub limit: usize,
}

pub(super) enum Outcome {
    Respond { response: Response, reply_to: ReplyTo, leftover: Vec<u8>, read_all: bool },
    Keep { leftover: Vec<u8> },
    Linger,
    Drop,
}

pub(super) struct Returned {
    pub token: Token,
    pub outcome: Outcome,
}

pub(super) fn borrow(stream: &mio::net::TcpStream) -> io::Result<TcpStream> {
    #[cfg(unix)]
    let socket = TcpStream::from(std::os::fd::AsFd::as_fd(stream).try_clone_to_owned()?);
    #[cfg(windows)]
    let socket = TcpStream::from(std::os::windows::io::AsSocket::as_socket(stream).try_clone_to_owned()?);
    socket.set_nonblocking(false)?;
    Ok(socket)
}

pub(super) fn serve(shared: Arc<Shared>, lent: Lent) {
    let Lent { token, worker, socket, head, leftover, reply_to, limit } = lent;
    let config = &shared.config;
    let _ = socket.set_read_timeout(Some(config.request_timeout));
    let _ = socket.set_write_timeout(Some(config.write_timeout));
    let link = Arc::new(Link::new(socket, worker, reply_to, config.keep_alive_timeout.as_secs()));
    let collect_by = Instant::now() + config.request_timeout;
    let run = AssertUnwindSafe(|| answer(&shared, &link, head, leftover, limit, collect_by));
    let outcome = panic::catch_unwind(run).unwrap_or_else(|_| {
        eprintln!("[w{worker}] a streamed request panicked outside its handler");
        Outcome::Linger
    });
    let outcome = if link.release().is_err() { Outcome::Drop } else { outcome };
    shared.give_back(worker, Returned { token, outcome });
}

fn answer(
    shared: &Shared,
    link: &Arc<Link>,
    head: Head,
    leftover: Vec<u8>,
    limit: usize,
    collect_by: Instant,
) -> Outcome {
    let Head { mut request, framing, expect_continue } = head;
    let reply_to = ReplyTo { keep_alive: link.keep_alive, head_only: link.head_only, version: link.version };
    let reader = BodyReader::socket(Arc::clone(link), leftover, framing, expect_continue, limit, collect_by);
    request.stream = Some(reader);
    let response = shared.dispatch(link.worker, request);
    let input = lock(&link.input).take();
    let read_all = input.as_ref().is_some_and(|end| end.done);
    let leftover = input.filter(|end| end.done).map(|end| end.leftover).unwrap_or_default();
    match link.finish() {
        Answered::No => Outcome::Respond { response, reply_to, leftover, read_all },
        Answered::Reusable if read_all => Outcome::Keep { leftover },
        Answered::Reusable | Answered::Closing => Outcome::Linger,
    }
}

impl Shared {
    fn give_back(&self, worker: usize, returned: Returned) {
        let Some(returns) = self.returns.get(worker) else {
            return;
        };
        let mut list = lock(returns);
        let wake = list.is_empty();
        list.push(returned);
        drop(list);
        if wake {
            let _ = self.delivery.wakers[worker].wake();
        }
    }
}
