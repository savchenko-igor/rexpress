use std::{
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};

use rexpress::{HttpServer, client, testing::TestClient};

fn app(addr: &str, trusted_proxies: &[&str]) -> HttpServer {
    let mut server = HttpServer::new(addr);
    server.set_trusted_proxies(trusted_proxies);
    server.get("/whoami", |req, res| {
        res.text(format!("{} {} {}", req.ip(), req.protocol(), req.hostname().unwrap_or("-")));
    });
    server
}

#[test]
fn a_client_cannot_forge_its_address_without_trusted_proxies() {
    let client = TestClient::new(app("127.0.0.1:0", &[]));
    let res = client
        .get("/whoami")
        .header("Host", "example.com:8080")
        .header("X-Forwarded-For", "203.0.113.7")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-Host", "evil.example")
        .send();
    assert_eq!(res.text(), "127.0.0.1 http example.com");
}

#[test]
fn a_trusted_proxy_gives_the_client_the_protocol_and_the_host() {
    let client = TestClient::new(app("127.0.0.1:0", &["127.0.0.1", "10.0.0.0/8"]));
    let res = client
        .get("/whoami")
        .header("X-Forwarded-For", "6.6.6.6, 203.0.113.7, 10.0.0.5")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-Host", "shop.example.com")
        .send();
    assert_eq!(res.text(), "203.0.113.7 https shop.example.com", "6.6.6.6 was written by the client");

    assert_eq!(client.get("/whoami").send().text(), "127.0.0.1 http localhost", "nothing forwarded");
    let ipv6 = client.get("/whoami").header("Host", "[::1]:8080").send();
    assert_eq!(ipv6.text(), "127.0.0.1 http [::1]");
}

fn serve(server: HttpServer, port: u16) {
    thread::spawn(move || server.handle_incoming_connections());
    for _ in 0..500 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the server did not start on port {port}");
}

#[test]
fn over_the_network_the_address_is_that_of_the_connection() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    serve(app(&format!("127.0.0.1:{port}"), &[]), port);
    let res = client::get(&format!("http://127.0.0.1:{port}/whoami"))
        .header("X-Forwarded-For", "203.0.113.7")
        .send()
        .unwrap();
    assert_eq!(res.text(), "127.0.0.1 http 127.0.0.1");
}
