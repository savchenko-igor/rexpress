use std::fmt::Write as _;

use super::{is_token, path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

impl SameSite {
    fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }
}

pub struct Cookie<'a> {
    header: &'a mut String,
    pair: String,
    path: String,
    domain: Option<String>,
    max_age: Option<u64>,
    http_only: bool,
    secure: bool,
    same_site: Option<SameSite>,
}

impl<'a> Cookie<'a> {
    pub(super) fn new(headers: &'a mut Vec<(String, String)>, name: &str, value: &str) -> Self {
        assert!(
            is_token(name),
            "res.cookie: {name:?} is not a cookie name; a name has letters, digits and !#$%&'*+-.^_`|~"
        );
        headers.push(("Set-Cookie".to_owned(), String::new()));
        let (_, header) = headers.last_mut().expect("the header was just added");
        let mut cookie = Self {
            header,
            pair: format!("{name}={}", encode(value)),
            path: "/".to_owned(),
            domain: None,
            max_age: None,
            http_only: false,
            secure: false,
            same_site: None,
        };
        cookie.write();
        cookie
    }

    pub fn max_age(&mut self, secs: u64) -> &mut Self {
        self.max_age = Some(secs);
        self.write()
    }

    pub fn path(&mut self, path: &str) -> &mut Self {
        self.path = attribute("path", path);
        self.write()
    }

    pub fn domain(&mut self, domain: &str) -> &mut Self {
        self.domain = Some(attribute("domain", domain));
        self.write()
    }

    pub fn http_only(&mut self) -> &mut Self {
        self.http_only = true;
        self.write()
    }

    pub fn secure(&mut self) -> &mut Self {
        self.secure = true;
        self.write()
    }

    pub fn same_site(&mut self, same_site: SameSite) -> &mut Self {
        self.same_site = Some(same_site);
        self.write()
    }

    fn write(&mut self) -> &mut Self {
        let header = &mut *self.header;
        header.clear();
        let _ = write!(header, "{}; Path={}", self.pair, self.path);
        if let Some(domain) = &self.domain {
            let _ = write!(header, "; Domain={domain}");
        }
        if let Some(secs) = self.max_age {
            let _ = write!(header, "; Max-Age={secs}");
        }
        if self.http_only {
            header.push_str("; HttpOnly");
        }
        if self.secure {
            header.push_str("; Secure");
        }
        if let Some(same_site) = self.same_site {
            let _ = write!(header, "; SameSite={}", same_site.as_str());
        }
        self
    }
}

fn attribute(name: &str, value: &str) -> String {
    let valid = value.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b';');
    assert!(valid, "res.cookie: the {name} {value:?} has ';' or a character other than printable ASCII");
    value.to_owned()
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub(super) fn parse(header: &str) -> Vec<(String, String)> {
    header
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| {
            let value = value.trim();
            let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
            (name.trim().to_owned(), path::decode(value).unwrap_or_else(|| value.to_owned()))
        })
        .filter(|(name, _)| !name.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::*;

    fn header(set: impl FnOnce(&mut Vec<(String, String)>)) -> String {
        let mut headers = Vec::new();
        set(&mut headers);
        assert_eq!(headers.len(), 1);
        let (name, value) = headers.remove(0);
        assert_eq!(name, "Set-Cookie");
        value
    }

    #[test]
    fn a_cookie_has_path_slash_and_the_attributes_that_are_set() {
        assert_eq!(header(|h| _ = Cookie::new(h, "theme", "dark")), "theme=dark; Path=/");
        let all = header(|h| {
            Cookie::new(h, "user", "alice")
                .same_site(SameSite::Strict)
                .secure()
                .http_only()
                .max_age(1800)
                .domain("example.com")
                .path("/account");
        });
        let expected = "user=alice; Path=/account; Domain=example.com; Max-Age=1800; HttpOnly; Secure; SameSite=Strict";
        assert_eq!(all, expected);
        let none = header(|h| {
            Cookie::new(h, "a", "1").same_site(SameSite::Lax).same_site(SameSite::None);
        });
        assert_eq!(none, "a=1; Path=/; SameSite=None", "a second call replaces the attribute");
    }

    #[test]
    fn values_are_encoded_like_encode_uri_component() {
        assert_eq!(encode("Ann Smith"), "Ann%20Smith");
        assert_eq!(encode("a;b=c,d\"e\\"), "a%3Bb%3Dc%2Cd%22e%5C");
        assert_eq!(encode("Ж"), "%D0%96");
        assert_eq!(encode("A-z_0.9!~*'()"), "A-z_0.9!~*'()");
        assert_eq!(encode("100%"), "100%25");
        assert_eq!(encode(r#"{"a":1}"#), "%7B%22a%22%3A1%7D");
    }

    #[test]
    fn the_cookie_header_is_parsed_and_decoded() {
        let cookies = parse(r#"SID=abc; user=Ann%20Smith;theme = "dark" ; name=%D0%96; bad=%E0%A4%A; empty=; =x; flag"#);
        let pairs: Vec<(&str, &str)> = cookies.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        assert_eq!(
            pairs,
            [("SID", "abc"), ("user", "Ann Smith"), ("theme", "dark"), ("name", "Ж"), ("bad", "%E0%A4%A"), ("empty", "")]
        );
        assert_eq!(parse("a=1; a=2")[0].1, "1", "the first of two pairs with one name is found");
        assert_eq!(parse("plus=a+b")[0].1, "a+b", "+ is not a space in a cookie");
        assert!(parse("").is_empty());
    }

    #[test]
    fn a_bad_name_or_attribute_panics() {
        let panics = |set: fn(&mut Vec<(String, String)>)| {
            panic::catch_unwind(|| set(&mut Vec::new())).expect_err("expected a panic");
        };
        panics(|h| _ = Cookie::new(h, "a b", "1"));
        panics(|h| _ = Cookie::new(h, "", "1"));
        panics(|h| {
            Cookie::new(h, "a", "1").path("/; Domain=evil.com");
        });
        panics(|h| {
            Cookie::new(h, "a", "1").domain("example.com\r\nX: 1");
        });
    }
}
