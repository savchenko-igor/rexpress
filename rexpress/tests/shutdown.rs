use std::{
    net::{TcpListener, TcpStream},
    process::{self, Command},
    thread,
    time::{Duration, Instant},
};

use rexpress::{HttpServer, client};

#[test]
fn sigterm_waits_for_the_handler_threads_and_stops_the_server() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = HttpServer::new(&format!("127.0.0.1:{port}"));
    server.set_handler_threads(2);
    server.get("/slow", |_req, res| {
        thread::sleep(Duration::from_millis(500));
        res.text("done");
    });
    let server = thread::spawn(move || server.handle_incoming_connections());
    let started = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(started.elapsed() < Duration::from_secs(5), "the server did not start");
        thread::sleep(Duration::from_millis(10));
    }

    let request = thread::spawn(move || client::get(&format!("http://127.0.0.1:{port}/slow")).send());
    thread::sleep(Duration::from_millis(150));
    let kill = Command::new("kill").args(["-TERM", &process::id().to_string()]).status().unwrap();
    assert!(kill.success());

    let answer = request.join().unwrap().unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.text(), "done");

    let stopping = Instant::now();
    while !server.is_finished() {
        assert!(stopping.elapsed() < Duration::from_secs(3), "the server did not stop");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "the port is still open");
}
