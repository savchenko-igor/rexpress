use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{self, Command},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rexpress::{HttpServer, websocket::Event};

fn open(port: u16, path: &str) -> TcpStream {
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
    stream
}

fn read_text(stream: &mut TcpStream) -> String {
    let mut head = [0; 2];
    stream.read_exact(&mut head).unwrap();
    assert_eq!(head, [0x81, head[1] & 0x7f], "a short text frame from the server");
    let mut payload = vec![0; usize::from(head[1])];
    stream.read_exact(&mut payload).unwrap();
    String::from_utf8(payload).unwrap()
}

#[test]
fn after_the_server_stops_the_handle_refuses_and_close_runs_for_the_dropped() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = HttpServer::new(&format!("127.0.0.1:{port}"));
    server.set_shutdown_timeout(1);
    let sockets = server.sockets();
    let closes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&closes);
    server.register_websocket("/ws", move |ws, event| match event {
        Event::Open => ws.send(format!("id:{}", ws.id())),
        Event::Close => {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        Event::Message(_) => {}
    });
    let server = thread::spawn(move || server.handle_incoming_connections());
    let started = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(started.elapsed() < Duration::from_secs(5), "the server did not start");
        thread::sleep(Duration::from_millis(10));
    }

    let mut silent = open(port, "/ws");
    let id: u64 = read_text(&mut silent).strip_prefix("id:").unwrap().parse().unwrap();
    assert!(sockets.send(id, "still open"));
    assert_eq!(read_text(&mut silent), "still open");

    let kill = Command::new("kill").args(["-TERM", &process::id().to_string()]).status().unwrap();
    assert!(kill.success());
    let _wake_the_worker = TcpStream::connect(("127.0.0.1", port));
    let stopping = Instant::now();
    while !server.is_finished() {
        assert!(stopping.elapsed() < Duration::from_secs(5), "the server did not stop");
        thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(closes.load(Ordering::SeqCst), 1, "Event::Close for the socket dropped at the timeout");
    assert!(!sockets.send(id, "after the stop"));
    assert!(!sockets.close(id));
    drop(silent);
}
