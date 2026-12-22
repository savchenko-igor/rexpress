use crate::{HttpError, Next, Request, Response};

type Check = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

pub struct BasicAuth {
    realm: String,
    users: Vec<(String, String)>,
    check: Option<Check>,
}

impl BasicAuth {
    pub fn new(realm: &str) -> Self {
        Self { realm: realm.to_owned(), users: Vec::new(), check: None }
    }

    pub fn user(mut self, name: &str, password: &str) -> Self {
        self.users.push((name.to_owned(), password.to_owned()));
        self
    }

    pub fn check<F>(mut self, check: F) -> Self
    where
        F: Fn(&str, &str) -> bool + Send + Sync + 'static,
    {
        self.check = Some(Box::new(check));
        self
    }

    fn allows(&self, user: &str, password: &str) -> bool {
        let listed = self.users.iter().fold(false, |found, (name, pass)| {
            found | (same(name, user) & same(pass, password))
        });
        listed || self.check.as_ref().is_some_and(|check| check(user, password))
    }
}

pub fn basic_auth(
    options: BasicAuth,
) -> impl Fn(&mut Request, &mut Response, Next<'_>) -> crate::Result + Send + Sync + 'static {
    if options.users.is_empty() && options.check.is_none() {
        panic!(r#"basic_auth: add a user or a check, such as BasicAuth::new("Files").user("ann", "secret")"#);
    }
    let realm = options.realm.replace('\\', "\\\\").replace('"', "\\\"");
    let challenge = format!(r#"Basic realm="{realm}", charset="UTF-8""#);
    move |req, res, next| {
        let user = req
            .header("authorization")
            .and_then(credentials)
            .filter(|(user, password)| options.allows(user, password));
        let Some((user, _)) = user else {
            res.set_header("WWW-Authenticate", challenge.as_str());
            return Err(HttpError::unauthorized("unauthorized"));
        };
        req.locals.insert("user", user);
        next.run(req, res);
        Ok(())
    }
}

fn credentials(header: &str) -> Option<(String, String)> {
    let (scheme, encoded) = header.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(decode_base64(encoded.trim())?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0);
    for byte in text.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

pub(super) fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).unwrap_or(&0) ^ b.get(i).unwrap_or(&0));
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_like_rfc_4648() {
        for (input, expected) in [("", ""), ("Zg==", "f"), ("Zm8=", "fo"), ("Zm9v", "foo"), ("Zm9vYmFy", "foobar")] {
            assert_eq!(decode_base64(input).unwrap(), expected.as_bytes());
        }
        assert_eq!(decode_base64("YW5uOnNlY3JldA==").unwrap(), b"ann:secret");
        assert_eq!(decode_base64("Zm9v!"), None);
    }

    #[test]
    fn credentials_come_from_the_basic_scheme() {
        let pair = |user: &str, password: &str| Some((user.to_owned(), password.to_owned()));
        assert_eq!(credentials("Basic YW5uOnNlY3JldA=="), pair("ann", "secret"));
        assert_eq!(credentials("basic  YW5uOnNlY3JldA=="), pair("ann", "secret"));
        assert_eq!(credentials("Basic YW5uOnM6Yw=="), pair("ann", "s:c"));
        assert_eq!(credentials("Bearer YW5uOnNlY3JldA=="), None);
        assert_eq!(credentials("Basic YW5u"), None);
    }

    #[test]
    fn same_compares_every_byte() {
        assert!(same("secret", "secret"));
        assert!(!same("secret", "secreT"));
        assert!(!same("secret", "secret2"));
        assert!(!same("", "a"));
        assert!(same("", ""));
    }
}
