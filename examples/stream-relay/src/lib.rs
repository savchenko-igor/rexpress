use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

use rexpress::{HttpError, HttpServer, Next, Request, Response, middleware::logger};

pub const IDLE: Duration = Duration::from_secs(30);

const HOME: &str = r#"<!DOCTYPE html>
<title>Stream relay</title>
<h1>Stream relay</h1>
<p>A body sent to <code>/relay</code> goes on to a TCP service piece by piece as it arrives, and what the
service answers comes back the same way, so there is no limit on the size of either.</p>
<pre>curl -T big.iso http://127.0.0.1:7888/relay
curl -T - http://127.0.0.1:7888/relay &lt; /dev/zero</pre>
<p>30 seconds without data from either side close the connection.</p>
"#;

pub fn app(addr: &str, target: &str) -> HttpServer {
    let mut server = HttpServer::new(addr);
    server.use_middleware("/", logger());
    server.get("/", |_req, res| res.html(HOME));
    let to = target.to_owned();
    server.handle_requests("/relay", move |req, res, next| relay(&to, req, res, next));
    let about = format!("PUT or POST a body here: it goes on to {target}, and its answer comes back\n");
    server.get("/relay", move |_req, res| res.text(about.clone()));
    server
}

fn relay(target: &str, req: &mut Request, res: &mut Response, next: Next<'_>) -> rexpress::Result {
    if !matches!(req.method.as_str(), "PUT" | "POST") {
        next.run(req, res);
        return Ok(());
    }
    let upstream = TcpStream::connect(target).map_err(|e| HttpError::new(502, format!("{target}: {e}")))?;
    upstream.set_read_timeout(Some(IDLE))?;
    upstream.set_write_timeout(Some(IDLE))?;
    let mut body = req.body_reader();
    body.set_idle_timeout(IDLE);
    let mut answer = res.body_writer();

    let started = Instant::now();
    let (sent, received) = thread::scope(|scope| {
        let sending = scope.spawn(|| {
            let sent = io::copy(&mut body, &mut &upstream);
            let _ = upstream.shutdown(if sent.is_ok() { Shutdown::Write } else { Shutdown::Both });
            sent
        });
        let received = io::copy(&mut &upstream, &mut answer);
        if received.is_err() {
            let _ = upstream.shutdown(Shutdown::Both);
        }
        let sent = sending.join().unwrap_or_else(|_| Err(io::Error::other("the sending side panicked")));
        (sent, received)
    });
    let (sent, received) = (sent?, received?);

    let seconds = started.elapsed().as_secs_f64();
    let speed = sent as f64 / 1e6 / seconds.max(1e-9);
    eprintln!("relayed {sent} B to {target} and {received} B back in {seconds:.1} s, {speed:.0} MB/s");
    Ok(())
}

pub fn meter(addr: &str) -> io::Result<String> {
    let listener = TcpListener::bind(addr)?;
    let bound = listener.local_addr()?.to_string();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || measure(&stream));
        }
    });
    Ok(bound)
}

fn measure(mut stream: &TcpStream) -> io::Result<()> {
    let started = Instant::now();
    let (mut total, mut shown) = (0, started);
    let mut piece = vec![0; 256 * 1024];
    loop {
        let n = stream.read(&mut piece)?;
        if n == 0 {
            return stream.write_all(format!("done: {}\n", progress(total, started)).as_bytes());
        }
        total += n as u64;
        if shown.elapsed() >= Duration::from_secs(1) {
            shown = Instant::now();
            stream.write_all(format!("{}\n", progress(total, started)).as_bytes())?;
        }
    }
}

fn progress(bytes: u64, started: Instant) -> String {
    let seconds = started.elapsed().as_secs_f64();
    format!("{bytes} bytes in {seconds:.1} s, {:.0} MB/s", bytes as f64 / 1e6 / seconds.max(1e-9))
}
