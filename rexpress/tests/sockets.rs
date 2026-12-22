use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use rexpress::{
    HttpServer, Sockets, client,
    testing::TestClient,
    websocket::{Event, Message, WebSocket},
};

type Closes = Arc<Mutex<HashMap<u64, usize>>>;

fn serve(workers: usize, handler_threads: usize, routes: impl FnOnce(&mut HttpServer)) -> u16 {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = HttpServer::new(&format!("127.0.0.1:{port}"));
    server.set_workers(workers);
    server.set_handler_threads(handler_threads);
    routes(&mut server);
    thread::spawn(move || server.handle_incoming_connections());
    for _ in 0..500 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return port;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the server did not start on port {port}");
}

struct Client {
    stream: TcpStream,
}

fn open(port: u16, path: &str) -> Client {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 101 "), "{}", String::from_utf8_lossy(&head));
    Client { stream }
}

impl Client {
    fn send_text(&mut self, text: &str) {
        let mask = [1, 2, 3, 4];
        let mut frame = vec![0x81];
        match u16::try_from(text.len()) {
            Ok(len) if len < 126 => frame.push(0x80 | len as u8),
            Ok(len) => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&len.to_be_bytes());
            }
            Err(_) => panic!("the test client sends texts up to 65535 bytes"),
        }
        frame.extend_from_slice(&mask);
        frame.extend(text.bytes().zip(mask.iter().cycle()).map(|(byte, key)| byte ^ key));
        self.stream.write_all(&frame).unwrap();
    }

    fn read_frame(&mut self) -> (u8, Vec<u8>) {
        let mut head = [0; 2];
        self.stream.read_exact(&mut head).unwrap();
        assert_eq!(head[1] & 0x80, 0, "a frame from the server is not masked");
        let len = match head[1] & 0x7f {
            126 => {
                let mut len = [0; 2];
                self.stream.read_exact(&mut len).unwrap();
                usize::from(u16::from_be_bytes(len))
            }
            127 => panic!("the test client reads frames up to 65535 bytes"),
            len => usize::from(len),
        };
        let mut payload = vec![0; len];
        self.stream.read_exact(&mut payload).unwrap();
        (head[0] & 0x0f, payload)
    }

    fn read_text(&mut self) -> String {
        let (opcode, payload) = self.read_frame();
        assert_eq!(opcode, 0x1, "a text frame, got {:?}", String::from_utf8_lossy(&payload));
        String::from_utf8(payload).unwrap()
    }

    fn read_close(&mut self) -> u16 {
        let (opcode, payload) = self.read_frame();
        assert_eq!(opcode, 0x8, "a close frame, got {:?}", String::from_utf8_lossy(&payload));
        u16::from_be_bytes([payload[0], payload[1]])
    }

    fn silent_for(&mut self, time: Duration) {
        self.stream.set_read_timeout(Some(time)).unwrap();
        let mut byte = [0];
        match self.stream.read(&mut byte) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            other => panic!("nothing should come for {time:?}, got {other:?}"),
        }
        self.stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    }

    fn id(&mut self) -> u64 {
        self.greeting().0
    }

    fn greeting(&mut self) -> (u64, usize) {
        let text = self.read_text();
        let parsed = text
            .strip_prefix("id:")
            .map(|rest| rest.split_once(" worker:").unwrap_or((rest, "0")))
            .and_then(|(id, worker)| Some((id.parse().ok()?, worker.parse().ok()?)));
        parsed.unwrap_or_else(|| panic!("the greeting id:<n> worker:<w>, got {text:?}"))
    }
}

fn relay(server: &mut HttpServer, closes: &Closes) {
    let sockets = server.sockets();
    let closes = Arc::clone(closes);
    server.use_middleware("/ws", |req, res, next| {
        req.locals.insert("worker", req.worker());
        next.run(req, res);
    });
    server.register_websocket("/ws", move |ws, event| match event {
        Event::Open => {
            let worker = ws.locals().get::<usize>("worker").copied().unwrap_or_default();
            ws.send(format!("id:{} worker:{worker}", ws.id()));
        }
        Event::Message(Message::Text(text)) => command(&sockets, ws, &text),
        Event::Message(Message::Binary(_)) => {}
        Event::Close => *closes.lock().unwrap().entry(ws.id()).or_default() += 1,
    });
}

fn command(sockets: &Sockets, ws: &mut WebSocket<'_>, text: &str) {
    let (verb, rest) = text.split_once(' ').unwrap_or((text, ""));
    let (to, text) = rest.split_once(' ').unwrap_or((rest, ""));
    let Ok(to) = to.parse::<u64>() else {
        return ws.send("bad command");
    };
    match verb {
        "to" => {
            let sent = sockets.send(to, text);
            ws.send(if sent { "sent" } else { "unknown" });
        }
        "order" => {
            ws.broadcast("b1");
            sockets.send(to, "t1");
            ws.broadcast("b2");
        }
        _ => ws.send("bad command"),
    }
}

fn closes_of(closes: &Closes, id: u64) -> usize {
    closes.lock().unwrap().get(&id).copied().unwrap_or_default()
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < limit, "{what} within {limit:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_message_reaches_only_the_socket_it_is_addressed_to() {
    let closes = Closes::default();
    let port = serve(1, 0, |server| relay(server, &closes));
    let (mut a, mut b, mut c) = (open(port, "/ws"), open(port, "/ws"), open(port, "/ws"));
    let (_, b_id, _) = (a.id(), b.id(), c.id());

    a.send_text(&format!("to {b_id} hello"));
    assert_eq!(b.read_text(), "hello");
    assert_eq!(a.read_text(), "sent");
    c.silent_for(Duration::from_millis(300));
    a.silent_for(Duration::from_millis(100));

    a.send_text(&format!("to {} hello", u64::MAX));
    assert_eq!(a.read_text(), "unknown");
}

#[test]
fn a_socket_on_another_worker_is_reached() {
    let closes = Closes::default();
    let port = serve(4, 0, |server| relay(server, &closes));
    let mut by_worker: HashMap<usize, Vec<(Client, u64)>> = HashMap::new();
    let (crowded, other) = (0..64)
        .find_map(|_| {
            let mut client = open(port, "/ws");
            let (id, worker) = client.greeting();
            by_worker.entry(worker).or_default().push((client, id));
            let crowded = by_worker.iter().find(|(_, sockets)| sockets.len() >= 2).map(|(worker, _)| *worker)?;
            let other = by_worker.keys().copied().find(|worker| *worker != crowded)?;
            Some((crowded, other))
        })
        .expect("64 sockets did not land as two on one worker and one on another");

    let (mut from, _) = by_worker.get_mut(&other).unwrap().remove(0);
    let mut neighbours = by_worker.remove(&crowded).unwrap();
    let (mut to, to_id) = neighbours.remove(0);
    let (mut bystander, _) = neighbours.remove(0);

    from.send_text(&format!("to {to_id} across"));
    assert_eq!(to.read_text(), "across");
    assert_eq!(from.read_text(), "sent");
    bystander.silent_for(Duration::from_millis(300));
}

#[test]
fn an_http_handler_sends_to_a_socket_and_learns_whether_it_is_open() {
    let port = serve(1, 2, |server| {
        let sockets = server.sockets();
        server.post("/notify/:id", move |req, res| {
            let sent = req.params["id"].parse().is_ok_and(|id| sockets.send(id, req.body_str().into_owned()));
            if sent {
                res.status(202).text("queued");
            } else {
                res.status(404).text("no such socket");
            }
        });
        server.register_websocket("/ws", |ws, event| {
            if event == Event::Open {
                ws.send(format!("id:{}", ws.id()));
            }
        });
    });
    let mut socket = open(port, "/ws");
    let id = socket.id();

    let notify = |id: u64| client::post(&format!("http://127.0.0.1:{port}/notify/{id}")).body("news").send().unwrap();
    assert_eq!(notify(id).status(), 202);
    assert_eq!(socket.read_text(), "news");
    assert_eq!(notify(id + 1000).status(), 404);
}

#[test]
fn a_thread_of_the_app_sends_at_any_moment() {
    let mut handle = None;
    let port = serve(1, 0, |server| {
        handle = Some(server.sockets());
        server.register_websocket("/ws", |ws, event| {
            if event == Event::Open {
                ws.send(format!("id:{}", ws.id()));
            }
        });
    });
    let sockets = handle.unwrap();
    let mut socket = open(port, "/ws");
    let id = socket.id();

    let sender = thread::spawn(move || {
        (1..=3)
            .map(|n| {
                thread::sleep(Duration::from_millis(50));
                sockets.send(id, format!("tick {n}"))
            })
            .collect::<Vec<_>>()
    });
    for n in 1..=3 {
        assert_eq!(socket.read_text(), format!("tick {n}"));
    }
    assert_eq!(sender.join().unwrap(), [true, true, true]);
}

#[test]
fn close_by_id_sends_1000_runs_close_once_and_ends_the_id() {
    let closes = Closes::default();
    let mut handle = None;
    let port = serve(1, 0, |server| {
        handle = Some(server.sockets());
        relay(server, &closes);
    });
    let sockets = handle.unwrap();
    let mut socket = open(port, "/ws");
    let id = socket.id();

    assert!(sockets.send(id, "last"));
    assert!(sockets.close(id));
    assert!(!sockets.send(id, "too late"), "the id ends at once");
    assert!(!sockets.close(id));

    assert_eq!(socket.read_text(), "last");
    assert_eq!(socket.read_close(), 1000);
    drop(socket);

    wait_for("Event::Close", Duration::from_secs(3), || closes_of(&closes, id) > 0);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(closes_of(&closes, id), 1);
    assert!(!sockets.send(id, "after"));
    assert!(!sockets.close(id));
}

#[test]
fn messages_to_one_socket_keep_their_order() {
    let closes = Closes::default();
    let mut handle = None;
    let port = serve(2, 0, |server| {
        handle = Some(server.sockets());
        relay(server, &closes);
    });
    let sockets = handle.unwrap();
    let mut target = open(port, "/ws");
    let target_id = target.id();

    let sender = thread::spawn(move || (0..200).all(|n| sockets.send(target_id, format!("m{n}"))));
    for n in 0..200 {
        assert_eq!(target.read_text(), format!("m{n}"));
    }
    assert!(sender.join().unwrap());

    let mut source = open(port, "/ws");
    source.id();
    source.send_text(&format!("order {target_id}"));
    let received: Vec<String> = (0..3).map(|_| target.read_text()).collect();
    assert_eq!(received, ["b1", "t1", "b2"]);
}

#[test]
fn an_unknown_or_gone_id_is_refused() {
    let closes = Closes::default();
    let mut handle = None;
    let port = serve(1, 0, |server| {
        handle = Some(server.sockets());
        relay(server, &closes);
    });
    let sockets = handle.unwrap();
    assert!(!sockets.send(u64::MAX, "nobody"));
    assert!(!sockets.close(u64::MAX));

    let mut socket = open(port, "/ws");
    let id = socket.id();
    assert!(sockets.send(id, "here"));
    drop(socket);

    wait_for("send to a gone socket returns false", Duration::from_secs(3), || !sockets.send(id, "gone"));
    wait_for("Event::Close", Duration::from_secs(3), || closes_of(&closes, id) > 0);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(closes_of(&closes, id), 1);
}

#[test]
fn the_handle_does_nothing_before_the_start_and_under_the_test_client() {
    let server = HttpServer::new("127.0.0.1:0");
    let sockets = server.sockets();
    assert!(!sockets.send(1, "before the start"));
    assert!(!sockets.close(1));

    let mut server = HttpServer::new("127.0.0.1:0");
    server.register_websocket("/ws", |ws, event| {
        if event == Event::Open {
            ws.send("hi");
        }
    });
    let sockets = server.sockets();
    let client = TestClient::new(server);
    client
        .get("/ws")
        .header("Upgrade", "websocket")
        .header("Connection", "Upgrade")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .expect_status(101);
    assert!(!sockets.send(1, "under the test client"));
    assert!(!sockets.close(1));
}

#[test]
fn the_handle_is_clone_send_sync_and_static() {
    fn any_thread<T: Clone + Send + Sync + 'static>() {}
    any_thread::<Sockets>();
}
