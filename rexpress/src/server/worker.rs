use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    io::{self, Read, Write},
    mem,
    panic::{self, AssertUnwindSafe},
    sync::{Arc, PoisonError, atomic::Ordering},
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use mio::{Events, Interest, Poll, Token, net::TcpListener};
use tungstenite::protocol::frame::coding::CloseCode;

use super::{
    BUSY_RESPONSE, FIRST_CONNECTION_TOKEN, Flow, LISTENER, MAX_WEBSOCKET_BACKLOG, MIN_READ_BUFFER, SERVER_NAME,
    SESSION_CLEANUP_INTERVAL, Shared, WAKER, WEBSOCKET_PING_INTERVAL,
    connection::{Connection, Flush, Permit, ReplyTo, Source},
    max_read_buffer,
    pool::{Done, HandlerPool, Job},
    signal,
    sockets::Outgoing,
    stream::{self, Lent, Outcome, Returned},
};
use crate::{
    http::{self, Body, Head, Parse, Response, Version},
    session,
    websocket::{Socket, Upgrade},
};

pub(super) struct Worker {
    id: usize,
    shared: Arc<Shared>,
    poll: Poll,
    listener: Option<TcpListener>,
    connections: HashMap<Token, Connection>,
    sockets: RefCell<HashMap<u64, Token>>,
    next_token: usize,
    timers: BinaryHeap<Reverse<(Instant, Token)>>,
    shutdown_deadline: Option<Instant>,
    date_cache: RefCell<(u64, String)>,
    pool: Option<Arc<HandlerPool>>,
}

impl Worker {
    pub fn new(
        id: usize,
        shared: Arc<Shared>,
        poll: Poll,
        listener: TcpListener,
        pool: Option<Arc<HandlerPool>>,
    ) -> Self {
        Self {
            id,
            shared,
            poll,
            listener: Some(listener),
            connections: HashMap::new(),
            sockets: RefCell::default(),
            next_token: FIRST_CONNECTION_TOKEN,
            timers: BinaryHeap::new(),
            shutdown_deadline: None,
            date_cache: RefCell::new((0, String::new())),
            pool,
        }
    }

    fn log(&self, message: &str) {
        eprintln!("[w{}] {message}", self.id);
    }

    pub fn run(mut self) {
        if let Some(hook) = &self.shared.worker_start
            && panic::catch_unwind(AssertUnwindSafe(|| hook(self.id))).is_err()
        {
            self.log("worker start hook panicked, the worker keeps running");
        }

        let mut events = Events::with_capacity(1024);
        let mut next_session_cleanup = Instant::now() + SESSION_CLEANUP_INTERVAL;

        loop {
            if signal::shutdown_requested() && self.shutdown_deadline.is_none() {
                self.begin_shutdown();
            }
            if let Some(deadline) = self.shutdown_deadline {
                if self.connections.is_empty() {
                    self.log("stopped");
                    return;
                }
                if Instant::now() >= deadline {
                    self.log(&format!("shutdown timeout, dropping {} connection(s)", self.connections.len()));
                    for conn in mem::take(&mut self.connections).into_values() {
                        self.finish(conn);
                    }
                    return;
                }
            }

            let mut wake_at = next_session_cleanup;
            if let Some(Reverse((at, _))) = self.timers.peek() {
                wake_at = wake_at.min(*at);
            }
            if let Some(deadline) = self.shutdown_deadline {
                wake_at = wake_at.min(deadline);
            }
            let timeout = wake_at.saturating_duration_since(Instant::now());

            if let Err(e) = self.poll.poll(&mut events, Some(timeout)) {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("poll failed: {e}");
            }

            for event in events.iter() {
                match event.token() {
                    LISTENER => self.accept_connections(),
                    WAKER => {}
                    token => self.handle_connection(token),
                }
            }

            self.deliver_answers();
            self.take_back();
            self.deliver_outbox();
            self.run_timers();

            if Instant::now() >= next_session_cleanup {
                if self.id == 0
                    && let Some(sessions) = &self.shared.sessions
                    && let Err(e) = sessions.store.cleanup_expired(session::now_secs())
                {
                    eprintln!("session store: cleanup failed: {e}");
                }
                next_session_cleanup = Instant::now() + SESSION_CLEANUP_INTERVAL;
            }
        }
    }

    fn begin_shutdown(&mut self) {
        self.log(&format!("shutdown: stop accepting, finishing {} connection(s)", self.connections.len()));

        for waker in &self.shared.delivery.wakers {
            let _ = waker.wake();
        }

        if let Some(mut listener) = self.listener.take() {
            let _ = self.poll.registry().deregister(&mut listener);
        }
        self.shutdown_deadline = Some(Instant::now() + self.shared.config.shutdown_timeout);

        let idle: Vec<Token> = self
            .connections
            .iter()
            .filter(|(_, conn)| conn.is_idle())
            .map(|(token, _)| *token)
            .collect();
        for token in idle {
            self.close(token);
        }
        for conn in self.connections.values_mut() {
            conn.close_after_write = true;
        }

        let sockets: Vec<Token> = self
            .connections
            .iter()
            .filter(|(_, conn)| conn.websocket.is_some())
            .map(|(token, _)| *token)
            .collect();
        for token in sockets {
            if let Some(conn) = self.connections.get_mut(&token)
                && let Some(socket) = conn.websocket.as_mut()
            {
                socket.going_away();
                conn.out.push(socket.take_output());
            }
            self.handle_connection(token);
        }
    }

    fn accept_connections(&mut self) {
        loop {
            let Some(listener) = self.listener.as_ref() else {
                return;
            };
            match listener.accept() {
                Ok((mut stream, addr)) => {
                    let config = &self.shared.config;
                    let Some(permit) = Permit::acquire(&self.shared.active_connections, config.max_connections) else {
                        let _ = stream.write(BUSY_RESPONSE);
                        continue;
                    };

                    let token = Token(self.next_token);
                    self.next_token += 1;

                    if self
                        .poll
                        .registry()
                        .register(&mut stream, token, Interest::READABLE | Interest::WRITABLE)
                        .is_ok()
                    {
                        let mut conn = Connection::new(token, stream, addr.ip().to_canonical(), permit);
                        self.schedule(&mut conn);
                        self.connections.insert(token, conn);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.log(&format!("accept error: {e}"));
                    return;
                }
            }
        }
    }

    fn handle_connection(&mut self, token: Token) {
        let Some(mut conn) = self.connections.remove(&token) else {
            return;
        };
        let flow = self.drive(&mut conn);
        self.settle(conn, flow);
    }

    fn settle(&mut self, mut conn: Connection, flow: Flow) {
        match flow {
            Flow::Keep => {
                self.schedule(&mut conn);
                self.connections.insert(conn.token, conn);
            }
            Flow::Close => self.finish(conn),
        }
    }

    fn deliver_answers(&mut self) {
        let answers = match &self.pool {
            Some(pool) => pool.take_done(self.id),
            None => return,
        };
        for Done { token, response } in answers {
            let Some(mut conn) = self.connections.remove(&token) else {
                continue;
            };
            let Some(reply_to) = conn.in_flight.take() else {
                self.connections.insert(token, conn);
                continue;
            };
            let flow = match self.answer(&mut conn, response, reply_to) {
                Some(flow) => flow,
                None => self.drive(&mut conn),
            };
            self.settle(conn, flow);
        }
    }

    fn take_back(&mut self) {
        let Some(returns) = self.shared.returns.get(self.id) else {
            return;
        };
        let returned = mem::take(&mut *returns.lock().unwrap_or_else(PoisonError::into_inner));
        for Returned { token, outcome } in returned {
            let Some(mut conn) = self.connections.remove(&token) else {
                continue;
            };
            conn.lent = false;
            let interest = Interest::READABLE | Interest::WRITABLE;
            let registered = self.poll.registry().register(&mut conn.stream, token, interest);
            if matches!(outcome, Outcome::Drop) || registered.is_err() {
                self.finish(conn);
                continue;
            }
            let flow = match outcome {
                Outcome::Respond { response, reply_to, leftover, read_all } => {
                    conn.read_buf = leftover;
                    if !read_all {
                        conn.close_after_write = true;
                    }
                    match self.answer(&mut conn, response, reply_to) {
                        Some(flow) => flow,
                        None => self.drive(&mut conn),
                    }
                }
                Outcome::Keep { leftover } if self.shutdown_deadline.is_none() => {
                    conn.read_buf = leftover;
                    conn.idle_since = Instant::now();
                    self.drive(&mut conn)
                }
                Outcome::Keep { .. } | Outcome::Linger | Outcome::Drop => {
                    conn.start_linger(self.shared.config.linger_timeout)
                }
            };
            self.settle(conn, flow);
        }
    }

    fn lend(&mut self, conn: &mut Connection, mut head: Head) -> Flow {
        let keep_alive = head.request.keep_alive() && !conn.close_after_write && self.shutdown_deadline.is_none();
        if !keep_alive {
            conn.close_after_write = true;
        }
        head.request.ip = conn.peer;
        let reply_to = ReplyTo { keep_alive, head_only: head.request.method == "HEAD", version: head.request.version };
        let limit = self.shared.body_limit(&head.request);
        let socket = match stream::borrow(&conn.stream) {
            Ok(socket) => socket,
            Err(e) => {
                self.log(&format!("cannot hand a connection to a stream handler: {e}"));
                return Flow::Close;
            }
        };
        let _ = self.poll.registry().deregister(&mut conn.stream);
        let leftover = mem::take(&mut conn.read_buf);
        let lent = Lent { token: conn.token, worker: self.id, socket, head, leftover, reply_to, limit };
        let shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new()
            .name(format!("stream-w{}", self.id))
            .spawn(move || stream::serve(shared, lent));
        match spawned {
            Ok(_) => {
                conn.lent = true;
                Flow::Keep
            }
            Err(e) => {
                self.log(&format!("cannot start a thread for a stream handler: {e}"));
                Flow::Close
            }
        }
    }

    fn close(&mut self, token: Token) {
        if let Some(conn) = self.connections.remove(&token) {
            self.finish(conn);
        }
    }

    fn finish(&self, mut conn: Connection) {
        if let Some(socket) = conn.websocket.as_mut() {
            self.shared.delivery.unregister(socket.id());
            self.sockets.borrow_mut().remove(&socket.id());
            let shared = &self.shared;
            socket.finish(&|path, message| shared.broadcast(path, message));
        }
        let _ = self.poll.registry().deregister(&mut conn.stream);
    }

    fn open_websocket(&self, conn: &mut Connection, upgrade: Upgrade) -> Flow {
        let shared = &self.shared;
        let id = shared.next_socket_id.fetch_add(1, Ordering::Relaxed);
        shared.delivery.register(id, self.id);
        self.sockets.borrow_mut().insert(id, conn.token);
        let broadcast = |path: &str, message: &_| shared.broadcast(path, message);
        let mut socket = Box::new(Socket::open(id, upgrade, WEBSOCKET_PING_INTERVAL, &broadcast));
        socket.receive(&mem::take(&mut conn.read_buf), &broadcast);
        conn.responding = false;
        conn.websocket = Some(socket);
        Self::drive_websocket(shared, conn)
    }

    fn drive_websocket(shared: &Shared, conn: &mut Connection) -> Flow {
        let Some(socket) = conn.websocket.as_mut() else {
            return Flow::Close;
        };
        let broadcast = |path: &str, message: &_| shared.broadcast(path, message);
        let mut chunk = [0u8; 16 * 1024];
        while !conn.peer_closed && !socket.is_closed() {
            match conn.stream.read(&mut chunk) {
                Ok(0) => conn.peer_closed = true,
                Ok(n) => socket.receive(&chunk[..n], &broadcast),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Flow::Close,
            }
        }
        conn.out.push(socket.take_output());
        if conn.out.queued() > MAX_WEBSOCKET_BACKLOG {
            return Flow::Close;
        }
        match conn.out.flush(&mut conn.stream, &mut conn.last_write) {
            Flush::Blocked => Flow::Keep,
            Flush::Error => Flow::Close,
            Flush::Done if conn.peer_closed => Flow::Close,
            Flush::Done if socket.is_closed() => conn.start_linger(shared.config.linger_timeout),
            Flush::Done => Flow::Keep,
        }
    }

    fn deliver_outbox(&mut self) {
        let Some(outbox) = self.shared.delivery.outboxes.get(self.id) else {
            return;
        };
        let pending = mem::take(&mut *outbox.lock().unwrap_or_else(PoisonError::into_inner));
        if pending.is_empty() {
            return;
        }

        let mut touched = Vec::new();
        let sockets = self.sockets.borrow();
        for outgoing in pending {
            match outgoing {
                Outgoing::Broadcast { path, message } => {
                    for (token, conn) in &mut self.connections {
                        if let Some(socket) = conn.websocket.as_mut().filter(|socket| socket.path() == path) {
                            socket.send(message.clone());
                            touched.push(*token);
                        }
                    }
                }
                Outgoing::Send { id, message } => {
                    if let Some((token, socket)) = Self::socket(&sockets, &mut self.connections, id) {
                        socket.send(message);
                        touched.push(token);
                    }
                }
                Outgoing::Close { id } => {
                    if let Some((token, socket)) = Self::socket(&sockets, &mut self.connections, id) {
                        socket.close(CloseCode::Normal);
                        touched.push(token);
                    }
                }
            }
        }
        drop(sockets);

        touched.sort_unstable();
        touched.dedup();
        for token in touched {
            if let Some(conn) = self.connections.get_mut(&token)
                && let Some(socket) = conn.websocket.as_mut()
            {
                conn.out.push(socket.take_output());
            }
            self.handle_connection(token);
        }
    }

    fn socket<'a>(
        sockets: &HashMap<u64, Token>,
        connections: &'a mut HashMap<Token, Connection>,
        id: u64,
    ) -> Option<(Token, &'a mut Socket)> {
        let token = *sockets.get(&id)?;
        let socket = connections.get_mut(&token)?.websocket.as_deref_mut()?;
        Some((token, socket))
    }

    fn drive(&mut self, conn: &mut Connection) -> Flow {
        if conn.lent {
            return Flow::Keep;
        }
        if conn.lingering.is_some() {
            return conn.drain_linger();
        }
        if conn.websocket.is_some() {
            return Self::drive_websocket(&self.shared, conn);
        }
        let mut full = false;
        if !conn.peer_closed {
            match self.read_available(conn) {
                Ok(stopped) => full = stopped,
                Err(()) => return Flow::Close,
            }
        }

        loop {
            match conn.out.flush(&mut conn.stream, &mut conn.last_write) {
                Flush::Blocked => return Flow::Keep,
                Flush::Error => return Flow::Close,
                Flush::Done => {}
            }

            if conn.responding {
                conn.responding = false;
                conn.idle_since = Instant::now();
                if conn.close_after_write {
                    return conn.start_linger(self.shared.config.linger_timeout);
                }
            }
            if conn.in_flight.is_some() {
                return Flow::Keep;
            }

            let shared = &self.shared;
            let parsed =
                conn.parser.advance_with(&conn.read_buf, |req| shared.streams(req), |req| shared.body_limit(req));
            match parsed {
                Parse::Incomplete if full => {
                    if conn.read_buf.len() >= self.read_limit(conn) {
                        return Flow::Close;
                    }
                    match self.read_available(conn) {
                        Ok(stopped) => full = stopped,
                        Err(()) => return Flow::Close,
                    }
                }
                Parse::Incomplete => {
                    conn.request_started = if conn.read_buf.is_empty() {
                        None
                    } else {
                        conn.request_started.or(Some(Instant::now()))
                    };
                    if conn.peer_closed {
                        return Flow::Close;
                    }
                    if self.shutdown_deadline.is_some() && conn.request_started.is_none() {
                        return Flow::Close;
                    }
                    return Flow::Keep;
                }
                Parse::ExpectContinue => {
                    conn.out.push(b"HTTP/1.1 100 Continue\r\n\r\n".to_vec());
                }
                Parse::Error(status) => {
                    conn.reset_request();
                    conn.close_after_write = true;
                    let response = Response::with_text(status, http::reason_phrase(status));
                    self.queue_response(conn, response, false, false, Version::Http11, false);
                }
                Parse::Head(head, consumed) => {
                    conn.read_buf.drain(..consumed);
                    conn.request_started = None;
                    return self.lend(conn, head);
                }
                Parse::Complete(mut request, consumed) => {
                    conn.read_buf.drain(..consumed);
                    if conn.read_buf.capacity() > MIN_READ_BUFFER {
                        conn.read_buf.shrink_to(MIN_READ_BUFFER);
                    }
                    conn.request_started = None;
                    request.ip = conn.peer;

                    let keep_alive =
                        request.keep_alive() && !conn.close_after_write && self.shutdown_deadline.is_none();
                    if !keep_alive {
                        conn.close_after_write = true;
                    }
                    let head_only = request.method == "HEAD";
                    let reply_to = ReplyTo { keep_alive, head_only, version: request.version };

                    if let Some(pool) = &self.pool {
                        pool.submit(Job { worker: self.id, token: conn.token, request });
                        conn.in_flight = Some(reply_to);
                        return Flow::Keep;
                    }
                    let response = self.shared.dispatch(self.id, request);
                    if let Some(flow) = self.answer(conn, response, reply_to) {
                        return flow;
                    }
                }
            }
        }
    }

    fn answer(&self, conn: &mut Connection, mut response: Response, reply_to: ReplyTo) -> Option<Flow> {
        let keep_alive = reply_to.keep_alive && !conn.close_after_write && self.shutdown_deadline.is_none();
        let upgrade = match response.upgrade.take() {
            Some(upgrade) if response.status == 101 && self.shutdown_deadline.is_none() => Some(upgrade),
            Some(_) if response.status == 101 => {
                response = Response::with_text(503, http::reason_phrase(503));
                None
            }
            _ => None,
        };
        let ReplyTo { head_only, version, .. } = reply_to;
        self.queue_response(conn, response, keep_alive, head_only, version, upgrade.is_some());
        upgrade.map(|upgrade| self.open_websocket(conn, upgrade))
    }

    fn read_limit(&self, conn: &Connection) -> usize {
        max_read_buffer(conn.parser.body_limit().unwrap_or(self.shared.config.max_body_size))
    }

    fn read_available(&self, conn: &mut Connection) -> Result<bool, ()> {
        let limit = self.read_limit(conn);
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let room = limit.saturating_sub(conn.read_buf.len()).min(chunk.len());
            if room == 0 {
                return Ok(true);
            }
            match conn.stream.read(&mut chunk[..room]) {
                Ok(0) => {
                    conn.peer_closed = true;
                    return Ok(false);
                }
                Ok(n) => conn.read_buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(()),
            }
        }
    }

    fn schedule(&mut self, conn: &mut Connection) {
        let Some(deadline) = conn.deadline(&self.shared.config) else {
            return;
        };
        if conn.timer_at.is_none_or(|at| deadline < at) {
            self.timers.push(Reverse((deadline, conn.token)));
            conn.timer_at = Some(deadline);
        }
    }

    fn run_timers(&mut self) {
        let now = Instant::now();
        while let Some(&Reverse((at, token))) = self.timers.peek() {
            if at > now {
                break;
            }
            self.timers.pop();

            let Some(conn) = self.connections.get_mut(&token) else {
                continue;
            };
            if conn.timer_at != Some(at) {
                continue;
            }
            conn.timer_at = None;

            match conn.deadline(&self.shared.config) {
                None => continue,
                Some(deadline) if deadline > now => {
                    self.timers.push(Reverse((deadline, token)));
                    conn.timer_at = Some(deadline);
                    continue;
                }
                Some(_) => {}
            }

            let Some(mut conn) = self.connections.remove(&token) else {
                continue;
            };
            let flow = self.on_timeout(&mut conn);
            self.settle(conn, flow);
        }
    }

    fn on_timeout(&mut self, conn: &mut Connection) -> Flow {
        if let Some(socket) = conn.websocket.as_mut() {
            if !conn.out.is_empty() || !socket.check_alive() {
                return Flow::Close;
            }
            conn.out.push(socket.take_output());
            return Self::drive_websocket(&self.shared, conn);
        }
        if conn.lingering.is_some() || !conn.out.is_empty() {
            return Flow::Close;
        }
        if conn.request_started.is_some() {
            conn.reset_request();
            conn.close_after_write = true;
            let response = Response::with_text(408, http::reason_phrase(408));
            self.queue_response(conn, response, false, false, Version::Http11, false);
            return self.drive(conn);
        }
        Flow::Close
    }

    fn queue_response(
        &self,
        conn: &mut Connection,
        response: Response,
        mut keep_alive: bool,
        head_only: bool,
        version: Version,
        upgrading: bool,
    ) {
        let Response { status, content_type, headers, body, .. } = response;
        if closes(&headers) {
            keep_alive = false;
            conn.close_after_write = true;
        }

        let bodyless = !http::has_body(status);
        let framing = if bodyless {
            Framing::None
        } else {
            match &body {
                Body::Empty if head_only => {
                    let length = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
                    Framing::Length(length.and_then(|(_, v)| v.trim().parse().ok()).unwrap_or(0))
                }
                Body::Empty => Framing::Length(0),
                Body::Bytes(bytes) => Framing::Length(bytes.len() as u64),
                Body::File { len, .. } => Framing::Length(*len),
                Body::Stream(_) if version == Version::Http11 => Framing::Chunked,
                Body::Stream(_) => Framing::UntilClose,
            }
        };
        if matches!(framing, Framing::UntilClose) {
            keep_alive = false;
            conn.close_after_write = true;
        }

        let connection = if upgrading {
            ConnectionHeader::Upgrade
        } else if keep_alive {
            ConnectionHeader::KeepAlive(self.shared.config.keep_alive_timeout.as_secs())
        } else {
            ConnectionHeader::Close
        };
        let content_type = content_type.filter(|_| !bodyless);
        let date = self.http_date();
        conn.out.push(head(status, content_type.as_deref(), &headers, &framing, connection, &date, self.id));

        if !head_only && !bodyless {
            match body {
                Body::Empty => {}
                Body::Bytes(bytes) => conn.out.push(bytes),
                Body::File { file, offset, len } => conn.out.set_source(Source::file(file, offset, len)),
                Body::Stream(iter) => conn.out.set_source(Source::Stream {
                    iter,
                    chunked: matches!(framing, Framing::Chunked),
                }),
            }
        }

        conn.responding = true;
        conn.last_write = Instant::now();
    }

    fn http_date(&self) -> String {
        let now = SystemTime::now();
        let secs = now.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let mut cache = self.date_cache.borrow_mut();
        if cache.0 != secs {
            *cache = (secs, http::format_http_date(now));
        }
        cache.1.clone()
    }
}

#[derive(Clone, Copy)]
pub(super) enum Framing {
    None,
    Length(u64),
    Chunked,
    UntilClose,
}

pub(super) enum ConnectionHeader {
    Upgrade,
    KeepAlive(u64),
    Close,
}

pub(super) fn closes(headers: &[(String, String)]) -> bool {
    let close = |value: &str| value.split(',').any(|token| token.trim().eq_ignore_ascii_case("close"));
    headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("connection") && close(value))
}

pub(super) fn head(
    status: u16,
    content_type: Option<&str>,
    headers: &[(String, String)],
    framing: &Framing,
    connection: ConnectionHeader,
    date: &str,
    worker: usize,
) -> Vec<u8> {
    let has = |name: &str| headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
    let mut head = Vec::with_capacity(256);
    let _ = write!(head, "HTTP/1.1 {status} {}\r\n", http::reason_phrase(status));
    if !has("date") {
        let _ = write!(head, "Date: {date}\r\n");
    }
    if !has("server") {
        let _ = write!(head, "Server: {SERVER_NAME}\r\n");
    }
    if let Some(content_type) = content_type {
        let _ = write!(head, "Content-Type: {content_type}\r\n");
    }
    match framing {
        Framing::Length(len) => {
            let _ = write!(head, "Content-Length: {len}\r\n");
        }
        Framing::Chunked => head.extend_from_slice(b"Transfer-Encoding: chunked\r\n"),
        Framing::None | Framing::UntilClose => {}
    }
    match connection {
        ConnectionHeader::Upgrade => head.extend_from_slice(b"Connection: Upgrade\r\n"),
        ConnectionHeader::KeepAlive(secs) => {
            let _ = write!(head, "Connection: keep-alive\r\nKeep-Alive: timeout={secs}\r\n");
        }
        ConnectionHeader::Close => head.extend_from_slice(b"Connection: close\r\n"),
    }
    for (name, value) in headers {
        if http::is_managed_header(name) {
            continue;
        }
        if !http::header_is_safe(name, value) {
            eprintln!("[w{worker}] dropping header {name:?} with CR/LF");
            continue;
        }
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.extend_from_slice(b"\r\n");
    head
}
