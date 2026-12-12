use std::{
    fmt::{self, Write as _},
    net::Ipv6Addr,
};

const DEFAULT_PORT: u16 = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Url {
    pub host: String,
    pub port: u16,
    pub authority: String,
    pub target: String,
}

impl Url {
    pub fn parse(text: &str) -> Result<Self, String> {
        check_bytes(text)?;
        let Some((scheme, rest)) = text.split_once("://") else {
            return Err(format!("{text:?} is not a URL: expected http://host/path"));
        };
        if scheme.eq_ignore_ascii_case("https") {
            return Err("https:// is not supported yet: the client speaks http:// only".to_owned());
        }
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(format!("the scheme {scheme:?} is not supported: the client speaks http:// only"));
        }

        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, target) = rest.split_at(end);
        if authority.contains('@') {
            return Err("a user name or password in the URL is not supported: send an Authorization header".to_owned());
        }
        let (host, port) = split_authority(authority)?;
        let authority = match (host.contains(':'), port) {
            (true, DEFAULT_PORT) => format!("[{host}]"),
            (true, port) => format!("[{host}]:{port}"),
            (false, DEFAULT_PORT) => host.clone(),
            (false, port) => format!("{host}:{port}"),
        };
        Ok(Self { host, port, authority, target: clean_target(target)? })
    }

    pub fn join(&self, location: &str) -> Result<Self, String> {
        let has_scheme = location.split_once("://").is_some_and(|(scheme, _)| {
            !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        });
        if has_scheme {
            return Self::parse(location);
        }
        if location.starts_with("//") {
            return Self::parse(&format!("http:{location}"));
        }

        let path = self.target.split('?').next().unwrap_or("/");
        let target = if location.starts_with('/') {
            location.to_owned()
        } else if location.starts_with('?') {
            format!("{path}{location}")
        } else {
            let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
            format!("{dir}{location}")
        };
        Ok(Self { target: clean_target(&target)?, ..self.clone() })
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "http://{}{}", self.authority, self.target)
    }
}

fn split_authority(authority: &str) -> Result<(String, u16), String> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (address, after) = rest.split_once(']').ok_or("the IPv6 address in the URL has no closing ']'")?;
        if address.parse::<Ipv6Addr>().is_err() {
            return Err(format!("{address:?} is not an IPv6 address"));
        }
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or(format!("unexpected {after:?} after the IPv6 address"))?),
        };
        (address, port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };

    if host.is_empty() {
        return Err("the URL has no host".to_owned());
    }
    if !host.contains(':') && !host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)) {
        return Err(format!("{host:?} is not a host name"));
    }
    let port = match port {
        None | Some("") => DEFAULT_PORT,
        Some(text) => match text.parse::<u16>() {
            Ok(port) if port > 0 && text.bytes().all(|b| b.is_ascii_digit()) => port,
            _ => return Err(format!("{text:?} is not a port")),
        },
    };
    Ok((host.to_ascii_lowercase(), port))
}

fn clean_target(target: &str) -> Result<String, String> {
    check_bytes(target)?;
    let target = target.split('#').next().unwrap_or("");
    let mut clean = String::with_capacity(target.len() + 1);
    if !target.starts_with('/') {
        clean.push('/');
    }
    for c in target.chars() {
        if c.is_ascii() {
            clean.push(c);
        } else {
            let mut bytes = [0; 4];
            for byte in c.encode_utf8(&mut bytes).bytes() {
                let _ = write!(clean, "%{byte:02X}");
            }
        }
    }
    Ok(clean)
}

fn check_bytes(text: &str) -> Result<(), String> {
    if text.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err("the URL has a space or a control character: percent-encode it as %20".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    #[test]
    fn urls_give_host_port_and_target() {
        let u = url("http://127.0.0.1:7878/api/users?page=2#top");
        assert_eq!((u.host.as_str(), u.port, u.authority.as_str()), ("127.0.0.1", 7878, "127.0.0.1:7878"));
        assert_eq!(u.target, "/api/users?page=2");
        assert_eq!(u.to_string(), "http://127.0.0.1:7878/api/users?page=2");

        let u = url("HTTP://Example.COM");
        assert_eq!(
            (u.host.as_str(), u.port, u.authority.as_str(), u.target.as_str()),
            ("example.com", 80, "example.com", "/")
        );
        assert_eq!(url("http://example.com:80?x=1").target, "/?x=1");
        assert_eq!(url("http://h/тест?q=ж").target, "/%D1%82%D0%B5%D1%81%D1%82?q=%D0%B6");

        let u = url("http://[::1]:8080/x");
        assert_eq!((u.host.as_str(), u.authority.as_str()), ("::1", "[::1]:8080"));
        assert_eq!(url("http://[::1]/").authority, "[::1]");
    }

    #[test]
    fn bad_urls_are_explained() {
        for (text, error) in [
            ("example.com/x", "\"example.com/x\" is not a URL: expected http://host/path"),
            ("https://example.com/", "https:// is not supported yet: the client speaks http:// only"),
            ("ftp://example.com/", "the scheme \"ftp\" is not supported: the client speaks http:// only"),
            ("http:///x", "the URL has no host"),
            ("http://a b/", "the URL has a space or a control character: percent-encode it as %20"),
            ("http://h/a b", "the URL has a space or a control character: percent-encode it as %20"),
            ("http://user:pw@h/", "a user name or password in the URL is not supported: send an Authorization header"),
            ("http://h:0/", "\"0\" is not a port"),
            ("http://h:99999/", "\"99999\" is not a port"),
            ("http://h:+80/", "\"+80\" is not a port"),
            ("http://h_ü/", "\"h_ü\" is not a host name"),
            ("http://[::1/", "the IPv6 address in the URL has no closing ']'"),
            ("http://[zz]/", "\"zz\" is not an IPv6 address"),
        ] {
            assert_eq!(Url::parse(text), Err(error.to_owned()), "{text}");
        }
    }

    #[test]
    fn redirects_resolve_against_the_current_url() {
        let base = url("http://h:8080/a/b/c?x=1");
        let join = |location: &str| base.join(location).map(|u| u.to_string());
        assert_eq!(join("http://other/z").as_deref(), Ok("http://other/z"));
        assert_eq!(join("//other:81/z").as_deref(), Ok("http://other:81/z"));
        assert_eq!(join("/root?y=2").as_deref(), Ok("http://h:8080/root?y=2"));
        assert_eq!(join("?y=2").as_deref(), Ok("http://h:8080/a/b/c?y=2"));
        assert_eq!(join("d#frag").as_deref(), Ok("http://h:8080/a/b/d"));
        assert!(join("https://h/").is_err());
    }
}
