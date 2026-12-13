use std::{
    any::Any,
    borrow::Cow,
    collections::HashMap,
    mem,
    net::IpAddr,
    ops::Index,
    sync::{Arc, OnceLock},
};

use super::{AppState, Locals, Multipart, cookie, form, multipart};
use crate::{BodyReader, HttpError};
use crate::session::{self, CookieUpdate, SESSION_COOKIE, Session, SessionHandle, Sessions, StoreError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Http10,
    Http11,
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub(crate) original_url: String,
    pub version: Version,
    pub(crate) headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub(crate) stream: Option<BodyReader>,
    pub params: Params,
    pub locals: Locals,
    pub(crate) state: Option<Arc<AppState>>,
    pub(crate) sessions: Option<Arc<Sessions>>,
    pub(crate) session: Option<Session>,
    pub(crate) session_loaded: bool,
    pub(crate) cookie_update: CookieUpdate,
    pub(crate) worker: usize,
    pub(crate) cookies: OnceLock<Vec<(String, String)>>,
    pub(crate) ip: IpAddr,
    pub(crate) via_proxy: bool,
}

impl Request {
    pub fn worker(&self) -> usize {
        self.worker
    }

    pub fn state<T: Any + Send + Sync>(&self) -> Arc<T> {
        AppState::expect(self.state.as_deref(), "req.state")
    }

    pub fn ip(&self) -> IpAddr {
        self.ip
    }

    pub fn protocol(&self) -> &str {
        self.forwarded("x-forwarded-proto").unwrap_or("http")
    }

    pub fn hostname(&self) -> Option<&str> {
        let host = self.forwarded("x-forwarded-host").or_else(|| self.header("host")).filter(|h| !h.is_empty())?;
        let port_from = if host.starts_with('[') { host.find(']').unwrap_or(0) } else { 0 };
        Some(host[port_from..].find(':').map_or(host, |colon| &host[..port_from + colon]))
    }

    fn forwarded(&self, name: &str) -> Option<&str> {
        if !self.via_proxy {
            return None;
        }
        let first = self.header(name)?.split(',').next().unwrap_or_default().trim();
        (!first.is_empty()).then_some(first)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn original_url(&self) -> &str {
        &self.original_url
    }

    pub fn header_has_token(&self, name: &str, token: &str) -> bool {
        self.header(name).is_some_and(|value| {
            value
                .split(',')
                .any(|t| t.trim().eq_ignore_ascii_case(token))
        })
    }

    pub fn query_param(&self, name: &str) -> Option<String> {
        form::pairs(&self.query).find(|(key, _)| key == name).map(|(_, value)| value)
    }

    pub fn form(&self) -> HashMap<String, String> {
        form::pairs(&self.body_str()).collect()
    }

    pub fn body_str(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    pub fn body_reader(&mut self) -> BodyReader {
        self.stream.take().unwrap_or_else(|| BodyReader::memory(mem::take(&mut self.body), usize::MAX))
    }

    pub(crate) fn collect_body(&mut self) -> Result<(), u16> {
        match self.stream.take() {
            Some(reader) => reader.collect(&mut self.body),
            None => Ok(()),
        }
    }

    fn unread(&self) -> Result<(), HttpError> {
        if self.stream.is_some() {
            return Err(HttpError::from(
                "the body is not read yet: take it with req.body_reader(), or pass the request on with next.run",
            ));
        }
        Ok(())
    }

    #[cfg(feature = "serde")]
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, HttpError> {
        self.unread()?;
        if !self.header("content-type").is_some_and(is_json_type) {
            return Err(HttpError::new(415, "expected a JSON body with Content-Type: application/json"));
        }
        serde_json::from_slice(&self.body).map_err(|e| HttpError::bad_request(format!("invalid JSON body: {e}")))
    }

    pub fn multipart(&self) -> Result<Multipart, HttpError> {
        self.unread()?;
        multipart::parse(self.header("content-type"), &self.body)
    }

    #[cfg(feature = "serde")]
    pub fn query_as<T: serde::de::DeserializeOwned>(&self) -> Result<T, HttpError> {
        serde_urlencoded::from_str(&self.query)
            .map_err(|e| HttpError::bad_request(format!("invalid query string: {e}")))
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies
            .get_or_init(|| cookie::parse(self.header("cookie").unwrap_or_default()))
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn session(&mut self) -> Result<SessionHandle<'_>, StoreError> {
        let sessions = self.load_session()?;
        let session = self.session.get_or_insert_with(Session::new);
        Ok(SessionHandle::new(session, sessions, &mut self.cookie_update))
    }

    pub fn existing_session(&mut self) -> Result<Option<SessionHandle<'_>>, StoreError> {
        let sessions = self.load_session()?;
        let cookie = &mut self.cookie_update;
        Ok(self.session.as_mut().map(|session| SessionHandle::new(session, sessions, cookie)))
    }

    fn load_session(&mut self) -> Result<Arc<Sessions>, StoreError> {
        let sessions = self.sessions.clone().ok_or("sessions are not enabled")?;
        if self.session_loaded {
            return Ok(sessions);
        }
        let id = self
            .cookie(SESSION_COOKIE)
            .filter(|id| session::is_valid_id(id))
            .map(str::to_owned);
        if let Some(id) = id
            && let Some((loaded, refreshed)) = sessions.load(&id, session::now_secs())?
        {
            self.session = Some(loaded);
            if refreshed {
                self.cookie_update = CookieUpdate::Set;
            }
        }
        self.session_loaded = true;
        Ok(sessions)
    }

    pub fn keep_alive(&self) -> bool {
        match self.version {
            Version::Http11 => !self.header_has_token("connection", "close"),
            Version::Http10 => self.header_has_token("connection", "keep-alive"),
        }
    }
}

#[cfg(feature = "serde")]
fn is_json_type(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    essence == "application/json" || (essence.starts_with("application/") && essence.ends_with("+json"))
}

#[derive(Clone, Debug, Default)]
pub struct Params(Vec<(String, String)>);

impl Params {
    pub(crate) fn new(values: Vec<(String, String)>) -> Self {
        Self(values)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

impl Index<&str> for Params {
    type Output = String;

    fn index(&self, name: &str) -> &String {
        match self.0.iter().find(|(n, _)| n == name) {
            Some((_, value)) => value,
            None => {
                let names: Vec<&str> = self.0.iter().map(|(n, _)| n.as_str()).collect();
                panic!("no route parameter {name:?}; the route has {names:?}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::Params;
    use crate::http::{Parse, RequestParser};

    #[test]
    fn query_and_form_are_parsed() {
        let raw = b"POST /login?next=%2Faccount&tab=a+b HTTP/1.1\r\nHost: h\r\nContent-Length: 26\r\n\r\nlogin=alice&password=x%26y";
        let Parse::Complete(req, _) = RequestParser::default().advance(raw, 1024) else {
            unreachable!()
        };
        assert_eq!(req.query_param("next").as_deref(), Some("/account"));
        assert_eq!(req.query_param("tab").as_deref(), Some("a b"));
        assert_eq!(req.query_param("missing"), None);

        let form = req.form();
        assert_eq!((form["login"].as_str(), form["password"].as_str()), ("alice", "x&y"));
    }

    #[test]
    fn params_are_read_by_name() {
        let params = Params::new(vec![("user".to_owned(), "7".to_owned()), ("post".to_owned(), "a b".to_owned())]);
        assert_eq!((params["user"].as_str(), params.get("post"), params.get("id")), ("7", Some("a b"), None));
        assert_eq!(format!("user {}", params["user"]), "user 7");
        assert_eq!(params.iter().collect::<Vec<_>>(), [("user", "7"), ("post", "a b")]);

        let caught = panic::catch_unwind(|| params["id"].len()).unwrap_err();
        let message = caught.downcast_ref::<String>().unwrap();
        assert_eq!(message, r#"no route parameter "id"; the route has ["user", "post"]"#);
    }
}
