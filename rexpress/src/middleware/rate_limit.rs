use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use crate::{HttpError, Next, Request, Response};

struct Windows {
    clients: HashMap<IpAddr, (Instant, u32)>,
    swept: Instant,
}

pub fn rate_limit(
    limit: u32,
    window_secs: u64,
) -> impl Fn(&mut Request, &mut Response, Next<'_>) -> crate::Result + Send + Sync + 'static {
    assert!(limit > 0 && window_secs > 0, "rate_limit: the limit and the window must be above 0");
    let window = Duration::from_secs(window_secs);
    let windows = Mutex::new(Windows { clients: HashMap::new(), swept: Instant::now() });
    move |req, res, next| {
        let now = Instant::now();
        let (count, left) = {
            let mut windows = windows.lock().unwrap_or_else(PoisonError::into_inner);
            if now.duration_since(windows.swept) >= window {
                windows.clients.retain(|_, (start, _)| now.duration_since(*start) < window);
                windows.swept = now;
            }
            let (start, count) = windows.clients.entry(req.ip()).or_insert((now, 0));
            if now.duration_since(*start) >= window {
                *start = now;
                *count = 0;
            }
            *count = count.saturating_add(1);
            (*count, window - now.duration_since(*start))
        };
        let reset = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        res.set_header("RateLimit-Limit", limit.to_string())
            .set_header("RateLimit-Remaining", limit.saturating_sub(count).to_string())
            .set_header("RateLimit-Reset", reset.to_string());
        if count > limit {
            res.set_header("Retry-After", reset.to_string());
            return Err(HttpError::new(429, "too many requests"));
        }
        next.run(req, res);
        Ok(())
    }
}
