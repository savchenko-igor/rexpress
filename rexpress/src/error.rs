use std::{
    any::Any,
    error::Error as StdError,
    fmt,
    panic::{self, AssertUnwindSafe},
};

use crate::{
    http::{Request, Response},
    json,
};

pub type Result<T = (), E = HttpError> = std::result::Result<T, E>;

#[derive(Debug)]
pub struct HttpError {
    status: u16,
    message: String,
    cause: Option<Box<dyn StdError + Send + Sync>>,
}

impl HttpError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), cause: None }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(401, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }

    pub fn unprocessable(message: impl Into<String>) -> Self {
        Self::new(422, message)
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn cause(&self) -> Option<&(dyn StdError + Send + Sync + 'static)> {
        self.cause.as_deref()
    }

    fn from_panic(payload: Box<dyn Any + Send>) -> Self {
        let message = match payload.downcast::<String>() {
            Ok(message) => *message,
            Err(payload) => payload.downcast_ref::<&str>().map_or("no message", |m| *m).to_owned(),
        };
        Self::from(format!("panicked: {message}"))
    }
}

impl<E: Into<Box<dyn StdError + Send + Sync>>> From<E> for HttpError {
    fn from(error: E) -> Self {
        Self { status: 500, message: "internal server error".to_owned(), cause: Some(error.into()) }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cause {
            Some(cause) => cause.fmt(f),
            None => f.write_str(&self.message),
        }
    }
}

#[diagnostic::on_unimplemented(
    message = "a handler or a middleware returns `()` or `rexpress::Result`, not `{Self}`",
    label = "the handler returns `{Self}`",
    note = "use `?` on other results and end the handler with `Ok(())`"
)]
pub trait IntoResult: sealed::Sealed {
    fn into_result(self) -> Result;
}

impl IntoResult for () {
    fn into_result(self) -> Result {
        Ok(())
    }
}

impl IntoResult for Result {
    fn into_result(self) -> Result {
        self
    }
}

impl IntoResult for sealed::Never {
    fn into_result(self) -> Result {
        self
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for () {}
    impl Sealed for super::Result {}
    impl Sealed for Never {}

    pub type Never = <fn() -> ! as Output>::Type;

    pub trait Output {
        type Type;
    }

    impl<T> Output for fn() -> T {
        type Type = T;
    }
}

pub(crate) type ErrorHandler = dyn Fn(&HttpError, &mut Request, &mut Response) + Send + Sync;

pub(crate) fn default_error_handler(error: &HttpError, req: &mut Request, res: &mut Response) {
    if error.status >= 500 {
        eprintln!("{} {} -> {}: {error}", req.method, req.path, error.status);
    }
    res.status(error.status).json_text(format!(r#"{{"error":"{}"}}"#, json::escape(&error.message)));
}

pub(crate) fn run_guarded(
    on_error: &ErrorHandler,
    req: &mut Request,
    res: &mut Response,
    run: impl FnOnce(&mut Request, &mut Response) -> Result,
) {
    let error = match panic::catch_unwind(AssertUnwindSafe(|| run(req, res))) {
        Ok(Ok(())) => return,
        Ok(Err(error)) => error,
        Err(payload) => HttpError::from_panic(payload),
    };
    res.break_stream();
    on_error(&error, req, res);
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::{
        StoreError,
        http::{Body, Parse, RequestParser},
    };

    fn request() -> Request {
        match RequestParser::default().advance(b"GET /x HTTP/1.1\r\nHost: h\r\n\r\n", 1024) {
            Parse::Complete(request, _) => request,
            _ => unreachable!(),
        }
    }

    fn answer(run: impl FnOnce(&mut Request, &mut Response) -> Result) -> (u16, String) {
        let mut res = Response::new();
        run_guarded(&default_error_handler, &mut request(), &mut res, run);
        let Body::Bytes(body) = res.body else { panic!("expected a byte body") };
        (res.status, String::from_utf8(body).unwrap())
    }

    #[test]
    fn an_http_error_gives_its_status_and_message() {
        let (status, body) = answer(|_req, _res| Err(HttpError::not_found(r#"no "todo" 7"#)));
        assert_eq!((status, body.as_str()), (404, r#"{"error":"no \"todo\" 7"}"#));
    }

    #[test]
    fn other_errors_give_500_and_keep_the_cause_out_of_the_answer() {
        let (status, body) = answer(|_req, _res| Err(io::Error::other("disk is full").into()));
        assert_eq!((status, body.as_str()), (500, r#"{"error":"internal server error"}"#));

        let error = HttpError::from(io::Error::other("disk is full"));
        assert_eq!(error.to_string(), "disk is full");
        assert!(error.cause().unwrap().downcast_ref::<io::Error>().is_some());
    }

    #[test]
    fn question_mark_converts_store_errors_text_and_parse_errors() {
        fn store() -> std::result::Result<(), StoreError> {
            Err("store is down".into())
        }
        fn run(case: u8) -> Result {
            match case {
                0 => store()?,
                1 => Err("plain text")?,
                _ => {
                    "x".parse::<u64>()?;
                }
            }
            Ok(())
        }
        let errors: Vec<String> = (0..3).map(|case| run(case).unwrap_err().to_string()).collect();
        assert_eq!(errors, ["store is down", "plain text", "invalid digit found in string"]);
    }

    #[test]
    fn a_panic_becomes_a_500_error() {
        let (status, body) = answer(|_req, res| {
            res.text("half done");
            panic!("boom {}", 7)
        });
        assert_eq!((status, body.as_str()), (500, r#"{"error":"internal server error"}"#));

        let caught = panic::catch_unwind(|| panic!("static text")).unwrap_err();
        assert_eq!(HttpError::from_panic(caught).to_string(), "panicked: static text");
    }

    #[test]
    fn a_success_leaves_the_answer_alone() {
        let made = answer(|_req, res| {
            res.status(201).text("made");
            Ok(())
        });
        assert_eq!(made, (201, "made".to_owned()));
    }
}
