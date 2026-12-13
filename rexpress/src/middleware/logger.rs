use std::time::{Duration, Instant};

use crate::{Next, Request, Response};

pub fn logger() -> impl Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static {
    |req, res, next| {
        let started = Instant::now();
        next.run(req, res);
        eprintln!("{}", line(req, res, started.elapsed()));
    }
}

fn line(req: &Request, res: &Response, took: Duration) -> String {
    let ms = took.as_secs_f64() * 1000.0;
    format!("[w{}] {} {} -> {} in {ms:.2} ms", req.worker(), req.method, req.path, res.status_code())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Parse, RequestParser};

    #[test]
    fn a_line_has_the_worker_method_path_status_and_time() {
        let raw = b"GET /account?tab=1 HTTP/1.1\r\nHost: h\r\n\r\n";
        let Parse::Complete(req, _) = RequestParser::default().advance(raw, 1024) else { panic!("not complete") };
        let mut res = Response::new();
        res.status(404);
        assert_eq!(line(&req, &res, Duration::from_micros(420)), "[w0] GET /account -> 404 in 0.42 ms");
    }
}
