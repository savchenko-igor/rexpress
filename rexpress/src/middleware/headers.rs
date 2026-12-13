use crate::{Next, Request, Response};

pub fn security_headers() -> impl Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static {
    |req, res, next| {
        res.set_header("X-Content-Type-Options", "nosniff")
            .set_header("X-Frame-Options", "SAMEORIGIN")
            .set_header("Referrer-Policy", "no-referrer");
        next.run(req, res);
    }
}

pub fn hsts(max_age_secs: u64) -> impl Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static {
    header("Strict-Transport-Security", format!("max-age={max_age_secs}"))
}

pub fn content_security_policy(policy: &str) -> impl Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static {
    header("Content-Security-Policy", policy.to_owned())
}

fn header(name: &'static str, value: String) -> impl Fn(&mut Request, &mut Response, Next<'_>) + Send + Sync + 'static {
    move |req, res, next| {
        res.set_header(name, value.as_str());
        next.run(req, res);
    }
}
