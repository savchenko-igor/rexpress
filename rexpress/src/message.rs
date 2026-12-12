use std::{fmt::Write as _, time::SystemTime};

use crate::http::parse_http_date;

const EXCERPT_CHARS: usize = 300;

macro_rules! method_shorthands {
    ($arg:ident -> $request:ty) => {
        $crate::message::method_shorthands!(@each $arg -> $request;
            get "GET", post "POST", put "PUT", patch "PATCH", delete "DELETE", head "HEAD", options "OPTIONS");
    };
    (@each $arg:ident -> $request:ty; $($name:ident $method:literal),*) => {
        $(
            #[doc = concat!("A `", $method, "` request.")]
            pub fn $name(&self, $arg: &str) -> $request {
                self.request($method, $arg)
            }
        )*
    };
}
pub(crate) use method_shorthands;

macro_rules! request_builder {
    ($request:ty) => {
        impl $request {
            pub fn header(mut self, name: &str, value: &str) -> Self {
                self.headers.push((name.to_owned(), value.to_owned()));
                self
            }

            pub fn cookie(mut self, name: &str, value: &str) -> Self {
                self.cookies.push((name.to_owned(), value.to_owned()));
                self
            }

            pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
                self.body = Some(body.into());
                self
            }

            #[cfg(feature = "serde")]
            #[track_caller]
            pub fn json<T: serde::Serialize + ?Sized>(self, value: &T) -> Self {
                let json = serde_json::to_string(value)
                    .unwrap_or_else(|e| panic!("{} {}: the request body is not JSON: {e}", self.method, self.target));
                self.json_text(json)
            }

            pub fn json_text(self, json: impl Into<String>) -> Self {
                self.default_header("Content-Type", "application/json").body(json.into())
            }

            pub fn form<K: AsRef<str>, V: AsRef<str>>(self, fields: impl IntoIterator<Item = (K, V)>) -> Self {
                let body = $crate::message::form_body(fields);
                self.default_header("Content-Type", "application/x-www-form-urlencoded").body(body)
            }

            fn default_header(self, name: &str, value: &str) -> Self {
                if self.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
                    self
                } else {
                    self.header(name, value)
                }
            }
        }
    };
}
pub(crate) use request_builder;

macro_rules! response_accessors {
    ($response:ty) => {
        impl $response {
            pub fn status(&self) -> u16 {
                self.status
            }

            pub fn header(&self, name: &str) -> Option<&str> {
                self.headers().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value)
            }

            pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
                self.headers.iter().map(|(name, value)| (name.as_str(), value.as_str()))
            }

            pub fn cookie(&self, name: &str) -> Option<&str> {
                self.set_cookies().find(|cookie| cookie.name == name).map(|cookie| cookie.value)
            }

            pub fn body(&self) -> &[u8] {
                &self.body
            }

            pub fn text(&self) -> std::borrow::Cow<'_, str> {
                String::from_utf8_lossy(&self.body)
            }

            fn set_cookies(&self) -> impl Iterator<Item = $crate::message::SetCookie<'_>> {
                self.headers()
                    .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
                    .filter_map(|(_, value)| $crate::message::SetCookie::parse(value))
            }

            fn excerpt(&self) -> String {
                $crate::message::excerpt(&self.body)
            }
        }
    };
}
pub(crate) use response_accessors;

pub(crate) fn request_head(
    method: &str,
    target: &str,
    host: &str,
    headers: &[(String, String)],
    cookies: &[(String, String)],
    body_len: Option<usize>,
) -> String {
    let has = |name: &str| headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
    let mut head = format!("{method} {target} HTTP/1.1\r\n");
    if !has("host") {
        let _ = write!(head, "Host: {host}\r\n");
    }
    for (name, value) in headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    if !cookies.is_empty() {
        let pairs: Vec<String> = cookies.iter().map(|(name, value)| format!("{name}={value}")).collect();
        let _ = write!(head, "Cookie: {}\r\n", pairs.join("; "));
    }
    if let Some(len) = body_len
        && !has("content-length")
        && !has("transfer-encoding")
    {
        let _ = write!(head, "Content-Length: {len}\r\n");
    }
    head.push_str("\r\n");
    head
}

pub(crate) fn excerpt(body: &[u8]) -> String {
    if body.is_empty() {
        return "(empty)".to_owned();
    }
    match std::str::from_utf8(body) {
        Ok(text) if text.chars().count() <= EXCERPT_CHARS => text.to_owned(),
        Ok(text) => {
            let start: String = text.chars().take(EXCERPT_CHARS).collect();
            format!("{start}... ({} bytes)", body.len())
        }
        Err(_) => format!("({} bytes, not UTF-8)", body.len()),
    }
}

pub(crate) fn form_body<K: AsRef<str>, V: AsRef<str>>(fields: impl IntoIterator<Item = (K, V)>) -> String {
    fields
        .into_iter()
        .map(|(name, value)| format!("{}={}", form_encode(name.as_ref()), form_encode(value.as_ref())))
        .collect::<Vec<_>>()
        .join("&")
}

fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

pub(crate) struct SetCookie<'a> {
    pub name: &'a str,
    pub value: &'a str,
    max_age: Option<i64>,
    expires: Option<SystemTime>,
}

impl<'a> SetCookie<'a> {
    pub fn parse(header: &'a str) -> Option<Self> {
        let mut parts = header.split(';');
        let (name, value) = parts.next()?.split_once('=')?;
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let mut cookie = Self { name, value: value.trim(), max_age: None, expires: None };
        for attribute in parts {
            let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
            match key.trim().to_ascii_lowercase().as_str() {
                "max-age" => cookie.max_age = value.trim().parse().ok(),
                "expires" => cookie.expires = parse_http_date(value.trim()),
                _ => {}
            }
        }
        Some(cookie)
    }

    pub fn removes(&self, now: SystemTime) -> bool {
        match self.max_age {
            Some(secs) => secs <= 0,
            None => self.expires.is_some_and(|at| at <= now),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::http::format_http_date;

    #[test]
    fn set_cookie_attributes_decide_removal() {
        let now = SystemTime::now();
        let kept = SetCookie::parse("SID=abc; Path=/; Max-Age=1800; HttpOnly; SameSite=Lax").unwrap();
        assert_eq!((kept.name, kept.value, kept.removes(now)), ("SID", "abc", false));

        assert!(SetCookie::parse("SID=; Path=/; Max-Age=0").unwrap().removes(now));

        let past = format_http_date(now - Duration::from_secs(60));
        assert!(SetCookie::parse(&format!("theme=dark; Expires={past}")).unwrap().removes(now));

        let future = format_http_date(now + Duration::from_secs(60));
        let cookie = format!("theme=dark; Expires={past}; Max-Age=60");
        assert!(!SetCookie::parse(&cookie).unwrap().removes(now), "Max-Age wins over Expires");
        assert!(!SetCookie::parse(&format!("theme=dark; expires={future}")).unwrap().removes(now));

        assert!(SetCookie::parse("no-equals-sign").is_none());
        assert!(SetCookie::parse("=value").is_none());
    }

    #[test]
    fn form_fields_are_encoded_like_browsers_do() {
        assert_eq!(form_encode("alice smith"), "alice+smith");
        assert_eq!(form_encode("a&b=c/d"), "a%26b%3Dc%2Fd");
        assert_eq!(form_encode("Ж"), "%D0%96");
        assert_eq!(form_body([("login", "a b"), ("next", "/x")]), "login=a+b&next=%2Fx");
    }

    #[test]
    fn the_head_has_host_cookies_and_length_unless_given() {
        let headers = [("Accept".to_owned(), "*/*".to_owned())];
        let cookies = [("a".to_owned(), "1".to_owned()), ("b".to_owned(), "2".to_owned())];
        assert_eq!(
            request_head("POST", "/x?y=1", "example.com:8080", &headers, &cookies, Some(5)),
            "POST /x?y=1 HTTP/1.1\r\nHost: example.com:8080\r\nAccept: */*\r\nCookie: a=1; b=2\r\nContent-Length: 5\r\n\r\n"
        );

        let own = [("host".to_owned(), "h".to_owned()), ("Transfer-Encoding".to_owned(), "chunked".to_owned())];
        assert_eq!(
            request_head("GET", "/", "localhost", &own, &[], Some(0)),
            "GET / HTTP/1.1\r\nhost: h\r\nTransfer-Encoding: chunked\r\n\r\n"
        );
    }

    #[test]
    fn an_excerpt_is_the_start_of_the_text() {
        assert_eq!(excerpt(b""), "(empty)");
        assert_eq!(excerpt(b"short"), "short");
        assert_eq!(excerpt(&[0xff, 0xfe]), "(2 bytes, not UTF-8)");
        let long = "x".repeat(EXCERPT_CHARS + 1);
        assert_eq!(excerpt(long.as_bytes()), format!("{}... (301 bytes)", "x".repeat(EXCERPT_CHARS)));
    }
}
