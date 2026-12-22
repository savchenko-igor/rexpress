#![doc = include_str!("../README.md")]

pub mod client;
mod error;
mod gzip;
pub mod http;
pub mod json;
mod message;
pub mod middleware;
mod server;
pub mod session;
pub mod testing;
mod views;
pub mod websocket;

pub use error::{HttpError, IntoResult, Result};
pub use http::{Cookie, Multipart, Request, Response, SameSite, SendBody, UploadedFile, html_escape};
pub use middleware::Next;
pub use server::{BodyReader, BodyWriter, HttpServer, Route, Router, StaticFiles};
pub use session::{MemorySessionStore, Session, SessionHandle, SessionStore, SessionValues, StoreError};
pub use views::{ViewData, ViewEngine};
pub use websocket::{Sockets, WebSocket};

#[cfg(test)]
pub(crate) mod test_support;
