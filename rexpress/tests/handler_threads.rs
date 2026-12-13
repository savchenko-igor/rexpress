use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

use rexpress::{
    HttpServer, MemorySessionStore, client,
    websocket::{Event, Message},
};

fn serve(threads: usize, routes: impl FnOnce(&mut HttpServer)) -> String {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = HttpServer::new(&format!("127.0.0.1:{port}"));
    server.set_handler_threads(threads);
    routes(&mut server);
    thread::spawn(move || server.handle_incoming_connections());
    for _ in 0..500 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return format!("http://127.0.0.1:{port}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the server did not start on port {port}");
}

fn slow_and_fast(wait: Duration) -> impl FnOnce(&mut HttpServer) {
    move |server| {
        server.get("/slow", move |_req, res| {
            thread::sleep(wait);
            res.text("slow");
        });
        server.get("/fast", |_req, res| res.text("fast"));
    }
}

fn fast_while_slow(url: &str) -> (Duration, String) {
    let slow = {
        let url = format!("{url}/slow");
        thread::spawn(move || client::get(&url).send().unwrap().text().into_owned())
    };
    thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    assert_eq!(client::get(&format!("{url}/fast")).send().unwrap().text(), "fast");
    (started.elapsed(), slow.join().unwrap())
}

#[test]
fn a_handler_that_waits_does_not_hold_up_other_connections() {
    let url = serve(4, slow_and_fast(Duration::from_millis(600)));
    let (fast, slow) = fast_while_slow(&url);
    assert!(fast < Duration::from_millis(300), "/fast took {fast:?}");
    assert_eq!(slow, "slow");
}

#[test]
fn without_handler_threads_a_handler_that_waits_holds_up_its_worker() {
    let url = serve(0, slow_and_fast(Duration::from_millis(600)));
    let (fast, slow) = fast_while_slow(&url);
    assert!(fast >= Duration::from_millis(400), "/fast took {fast:?}");
    assert_eq!(slow, "slow");
}

#[test]
fn pipelined_requests_get_their_answers_in_order() {
    let url = serve(4, slow_and_fast(Duration::from_millis(300)));
    let mut stream = TcpStream::connect(url.trim_start_matches("http://")).unwrap();
    stream
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\nGET /fast HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answers = String::new();
    stream.read_to_string(&mut answers).unwrap();

    assert_eq!(answers.matches("HTTP/1.1 200 OK").count(), 2, "{answers}");
    let (slow, fast) = (answers.find("\r\n\r\nslow").unwrap(), answers.find("\r\n\r\nfast").unwrap());
    assert!(slow < fast, "{answers}");
}

#[test]
fn a_handler_may_take_longer_than_the_keep_alive_timeout() {
    let url = serve(2, |server| {
        server.set_keep_alive_timeout(1);
        slow_and_fast(Duration::from_millis(1500))(server);
    });
    let res = client::get(&format!("{url}/slow")).send().unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.text(), "slow");
}

#[test]
fn a_panic_on_a_handler_thread_is_a_500_and_the_thread_goes_on() {
    let url = serve(1, |server| {
        server.get("/panic", |_req, _res| panic!("boom"));
        server.get("/fast", |_req, res| res.text("fast"));
    });
    assert_eq!(client::get(&format!("{url}/panic")).send().unwrap().status(), 500);
    assert_eq!(client::get(&format!("{url}/fast")).send().unwrap().text(), "fast");
}

#[test]
fn the_answer_to_a_client_that_left_is_dropped() {
    let url = serve(2, slow_and_fast(Duration::from_millis(300)));
    let mut stream = TcpStream::connect(url.trim_start_matches("http://")).unwrap();
    stream.write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    drop(stream);

    assert_eq!(client::get(&format!("{url}/fast")).send().unwrap().text(), "fast");
    thread::sleep(Duration::from_millis(400));
    assert_eq!(client::get(&format!("{url}/fast")).send().unwrap().text(), "fast");
}

#[test]
fn streams_head_sessions_and_the_worker_index_work_on_handler_threads() {
    let url = serve(2, |server| {
        server.enable_sessions(MemorySessionStore::new(), 60);
        server.get("/numbers", |_req, res| res.stream((1..=3).map(|n| format!("{n}\n"))));
        server.get("/fast", |_req, res| res.text("fast"));
        server.post("/visit", |req, res| {
            let mut session = req.session()?;
            let visits = session.get("visits").map_or(0, |v| v.parse().unwrap()) + 1;
            session.set(("visits", visits.to_string()))?;
            res.text(format!("visit {visits} on worker {}", req.worker()));
            Ok(())
        });
    });

    assert_eq!(client::get(&format!("{url}/numbers")).send().unwrap().text(), "1\n2\n3\n");
    let head = client::head(&format!("{url}/fast")).send().unwrap();
    assert_eq!((head.header("content-length"), head.body().len()), (Some("4"), 0));

    let first = client::post(&format!("{url}/visit")).send().unwrap();
    assert_eq!(first.text(), "visit 1 on worker 0");
    let sid = first.cookie("SID").unwrap().to_owned();
    let second = client::post(&format!("{url}/visit")).cookie("SID", &sid).send().unwrap();
    assert_eq!(second.text(), "visit 2 on worker 0");
}

struct Suffix(&'static str);

#[test]
fn a_websocket_opens_through_the_handler_threads_and_runs_on_the_worker() {
    let url = serve(2, |server| {
        server.set_state(Suffix("!"));
        server.use_middleware("/echo", |req, res, next| {
            req.locals.insert("prefix", "re: ");
            next.run(req, res);
        });
        server.register_websocket("/echo", |ws, event| {
            if let Event::Message(Message::Text(text)) = event {
                let prefix = ws.locals().get::<String>("prefix").cloned().unwrap_or_default();
                let reply = format!("{prefix}{text}{}", ws.state::<Suffix>().0);
                ws.send(reply);
            }
        });
    });
    let mut stream = TcpStream::connect(url.trim_start_matches("http://")).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream
        .write_all(
            b"GET /echo HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        )
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    assert!(head.starts_with(b"HTTP/1.1 101 Switching Protocols\r\n"), "{}", String::from_utf8_lossy(&head));

    let mask = [1, 2, 3, 4];
    let mut frame = vec![0x81, 0x80 | 2];
    frame.extend_from_slice(&mask);
    frame.extend(b"hi".iter().zip(mask).map(|(byte, key)| byte ^ key));
    stream.write_all(&frame).unwrap();
    let mut echo = [0; 9];
    stream.read_exact(&mut echo).unwrap();
    assert_eq!(&echo[..2], [0x81, 7], "an unmasked text frame of 7 bytes");
    assert_eq!(&echo[2..], b"re: hi!", "the locals of the handshake and the app's state");
}
