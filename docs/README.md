# rexpress

A lightweight multithreaded HTTP/1.1 and WebSocket server for Rust in the Node.js style, built
on [mio](https://crates.io/crates/mio) and [tungstenite](https://crates.io/crates/tungstenite).
The HTTP parser, gzip, sessions, an HTTP client and a test client are part of the library, and
JSON goes through [serde](https://serde.rs).

## Contents

**Start**
- [Highlights](#highlights) and [Features](#features): what rexpress is and does
- [Quick start](#quick-start): a server in a few lines
- [Examples](#examples): eleven apps to run and read
- [Dependencies](#dependencies)
- [License](#license): MIT or Apache-2.0, at your option

**Writing an app**
- [Routing](#routing): `server.get("/users/:id", ...)`, [route parameters](#route-parameters),
  [routers](#routers) for parts of the app, [shared state](#shared-state)
- [Request](#request) and [Response](#response): what a handler reads and sends,
  [cookies](#cookies), [redirects](#redirects)
- [Middleware](#middleware): code that runs before handlers, such as a login check,
  [middleware of one route](#middleware-of-one-route) and [bundled middleware](#bundled-middleware):
  a request log, security headers, CORS, a rate limit, Basic and Digest authentication
- [Errors](#errors): `?`, `HttpError` and `on_error`
- [WebSocket](#websocket)
- [JSON](#json): structs in and out through serde
- [Uploads and the body limit](#uploads-and-the-body-limit): files from a form with
  `req.multipart()`, a larger limit for one route
- [Streams](#streams): bodies of any size, read and sent piece by piece with `handle_requests`
- [HTTP client](#http-client): requests to other services, [its errors](#errors-of-the-client)
- [Static files](#static-files): [several directories](#several-directories), [caching](#caching),
  [single-page apps](#single-page-apps)
- [Templates](#templates): pages with values, `res.render("account", &user)`,
  [your own engine](#your-own-engine) such as React rendered on the server
- [Sessions](#sessions): [your own store](#custom-session-store), [locking](#locking)

**Running it**
- [Workers and shutdown](#workers-and-shutdown): one thread per core, Ctrl+C
- [Handler threads](#handler-threads): handlers that wait on a database
- [Timeouts and limits](#timeouts-and-limits)
- [Behind a proxy](#behind-a-proxy): nginx in front, the client's address

**Testing and measuring**
- [Testing your app](#testing-your-app): requests without a port, like supertest
- [Project layout](#project-layout), [Tests](#tests), [Benchmark](#benchmark) and
  [the comparison with Express](#compared-with-express)

## Highlights

- **Node.js-style handlers.** A route is a closure that gets the request and the response,
  `|req, res|`, like `(req, res) => ...` in Express. The response sends text, HTML, JSON, a
  buffer, a byte array, a file by its path or a stream. A handler that can fail returns
  `rexpress::Result` and uses `?`.
- **Monolithic build.** Your handlers and the server with HTTP, WebSocket, static file serving,
  gzip, sessions and JSON compile into one native binary. The library's direct dependencies are
  mio, tungstenite and, for JSON with structs, serde, with no async runtime. Static files and
  the frontend bundle stay on disk and are read from the directory you configure. The `react-ssr` example links V8 into the same binary and renders React inside
  the server process: Node.js is used to build the frontend bundle, the running server does
  not need it.

| Express (Node.js) | rexpress |
|---|---|
| `app.get("/", (req, res) => res.send("Hi"))` | `server.get("/", \|_req, res\| res.send("Hi"))` |
| `app.route("/users").get(list).post(create)` | `server.route("/users").get(list).post(create)` |
| `app.get("/users/:id", ...)` with `req.params.id` | `server.get("/users/:id", ...)` with `req.params["id"]` |
| `express.Router()`, then `app.use("/todos", router)` | `Router::new()`, then `server.mount("/todos", router)`; see [Routers](#routers) |
| `throw createError(404, "no such todo")` with `http-errors` | `return Err(HttpError::not_found("no such todo"))` |
| error middleware `app.use((err, req, res, next) => ...)` | `server.on_error(\|err, req, res\| ...)` |
| `res.status(201).json(todo)` | `res.status(201).json(&todo)`, where `Todo` derives `Serialize` |
| `req.body` after `express.json()` | `let todo: NewTodo = req.json()?;`, see [JSON](#json) |
| `express.json({ limit: "10mb" })` | `server.set_max_body_size(10 * 1024 * 1024)` |
| `upload.single("photo")` with multer, then `req.file` | `let form = req.multipart()?;`, then `form.file("photo")` |
| `req.pipe(fs.createWriteStream(path))`, `res.write(chunk)` | `io::copy(&mut req.body_reader(), &mut file)?`, `res.body_writer()` under `server.handle_requests("/files", ...)`; see [Streams](#streams) |
| `await fetch(url)` | `client::get(url).send()?`, see [HTTP client](#http-client) |
| `await db.query(sql)` in an `async` handler | a blocking query in the handler, after `server.set_handler_threads(128)`; see [Handler threads](#handler-threads) |
| `res.sendFile(path)` | `res.send_file(path)` |
| `app.set("view engine", "hbs")`, then `res.render("account", user)` | `server.set_views("views")`, then `res.render("account", &user)?`; see [Templates](#templates) |
| `app.use("/account", (req, res, next) => ...)` | `server.use_middleware("/account", \|req, res, next\| ...)` |
| `app.get("/admin", requireLogin, adminPage)` | `server.route("/admin").with(require_login).get(admin_page)`; see [Middleware of one route](#middleware-of-one-route) |
| `morgan`, `helmet`, `cors`, `express-rate-limit`, `express-basic-auth` and `http-auth` from npm | `logger()`, `security_headers()`, `cors(Cors::new())`, `rate_limit(100, 60)`, `basic_auth(BasicAuth::new("Files"))` and `digest_auth(DigestAuth::new("Files"))` from `rexpress::middleware`; see [Bundled middleware](#bundled-middleware) |
| `app.use("/assets", express.static("public", { maxAge: "1d" }))` | `server.serve_static("/assets", "public").max_age(24 * 60 * 60)`; see [Static files](#static-files) |
| `connect-history-api-fallback` for a single-page app | `server.serve_static("/", "dist").fallback("index.html")`; see [Single-page apps](#single-page-apps) |
| `req.session` with `express-session` | `req.session()` after `server.enable_sessions(MemorySessionStore::new(), ttl_secs)` |
| `res.cookie("user", name, { maxAge: 1800000 })`, `res.clearCookie("user")` | `res.cookie("user", &name).max_age(30 * 60)`, `res.clear_cookie("user")`; see [Cookies](#cookies) |
| `res.redirect("/login")` sends `302` | `res.redirect("/login")` sends `303`; see [Redirects](#redirects) |
| `res.redirect(301, "/new")` | `res.redirect_with(301, "/new")` |
| `res.locals.user = user` in a middleware | `req.locals.insert("user", user)`, then `req.locals.get::<User>("user")`; see [Middleware](#middleware) |
| a database pool shared by the handlers, or `app.locals` | `server.set_state(pool)`, then `req.state::<Pool>()`; see [Shared state](#shared-state) |
| a `Map` of `ws` clients by id, then `client.send(text)` from anywhere | `let sockets = server.sockets();`, then `sockets.send(id, text)` from any thread; see [WebSocket](#websocket) |
| `req.ip` with `app.set("trust proxy", "loopback")` | `req.ip()` with `server.set_trusted_proxies(["127.0.0.1"])`; see [Behind a proxy](#behind-a-proxy) |
| `cluster` module, one process per core | `server.set_workers(HttpServer::available_cores())`, one thread per core |
| `app.listen(8080)` | `HttpServer::new("0.0.0.0:8080")`, then `server.handle_incoming_connections()` |
| supertest: `request(app).get("/").expect(200)` | `TestClient::new(app()).get("/").send().expect_status(200)`, see [Testing your app](#testing-your-app) |

Handlers are synchronous: a handler fills in `res` and returns, and then rexpress sends the
response. Handlers that wait on a database run on [handler threads](#handler-threads).

## Features

- Multi-core mode on Linux: one worker thread per CPU core, each with its own event loop and
  `SO_REUSEPORT` socket
- Handler threads for handlers that wait on a database or another service, while the workers go
  on serving other connections
- Keep-alive, pipelining, chunked bodies in both directions, streaming responses
- Static files from several directories under any prefixes, with `Content-Type`, `ETag` / `304`,
  single-range `Range` requests, gzip, `max-age` and a fallback page for single-page apps
- Express-style routing: `server.get`, `server.post`, ..., `server.all` and `server.route`,
  with parameters `/users/:id` and wildcards `/files/*path`, and routers that a module builds
  and `server.mount` puts under a prefix
- Express-style middleware by path prefix or on one route, which passes values of any type to
  the handler in `req.locals`
- Bundled middleware: a request log, security headers, CORS, a rate limit, and Basic and Digest
  authentication
- App-wide state, such as a database pool, that every handler reads with `req.state::<T>()`
- Handlers and middleware that return `rexpress::Result`, and `HttpError` for answers such as
  `404`
- JSON with structs through serde: `res.json(&todo)`, `req.json::<NewTodo>()`,
  `req.query_as::<Filter>()`
- Templates: `res.render("account", &user)` with every value escaped, or your own engine, such
  as React rendered in V8
- File uploads from HTML forms with `req.multipart()`, and a body limit for the server and for
  each route
- Bodies of any size in both directions: under `handle_requests` a handler gets the request
  right after its head, reads the body as it arrives and sends its answer as it writes it
- An HTTP client for calls to other services, with keep-alive connections, timeouts and
  redirects
- WebSocket on the same port, with broadcast to every connected client across all workers, and
  messages to one connection by its id from any thread
- Server-side sessions in memory or in your own storage
- Cookies with Express's options: `res.cookie("user", &name).max_age(30 * 60).http_only()`
- The client's address, `req.ip()`, also behind nginx and other proxies
- Slowloris timeouts, a connection limit, graceful shutdown on Ctrl+C and SIGTERM
- A per-worker startup hook for thread-local resources such as a warm V8 isolate
- A test client that sends requests into the app in-process, like supertest

## Quick start

```toml
[dependencies]
rexpress = "0.6"
```

```rust
use rexpress::HttpServer;

fn main() {
    let mut server = HttpServer::new("127.0.0.1:8080");
    server.set_workers(HttpServer::available_cores());
    server.get("/", |_req, res| res.text("Hello, world!"));
    server.handle_incoming_connections();
}
```

`handle_incoming_connections` blocks until the server is stopped with Ctrl+C or SIGTERM.

Requires Rust 1.88 or newer (edition 2024) and Linux with kernel 3.17 or newer and glibc 2.25 or
newer (or musl 1.1.20), or macOS 10.12 or newer: session IDs come from `getentropy`. On macOS the
server runs one worker (see [Workers and shutdown](#workers-and-shutdown)). On Windows, use WSL.

## Examples

| Example | Address | What it shows |
|---|---|---|
| `basic` | http://127.0.0.1:7878 | Pages, an account page from a template, login and logout with a cookie for the page's JavaScript and the client's address, JSON API, NDJSON streaming, static files, sessions stored as JSON files |
| `react-ssr` | http://127.0.0.1:7879 | React rendered in V8 inside the server by its own view engine, hydration in the browser, sessions in memory |
| `websocket-chat` | http://127.0.0.1:7881 | Chat in the browser over WebSocket: the name comes once in `/chat?name=Ann` and a middleware checks it; broadcast to every open tab, online counter |
| `auth-middleware` | http://127.0.0.1:7880 | Middleware on the account routes that sends visitors who are not logged in to a login form, an account page, both from templates, name change over a JSON API, sessions in memory, and the bundled request log, security headers and 5 login tries a minute |
| `http-proxy` | http://127.0.0.1:7882 | An HTTP gate: passes every request on to another server with the HTTP client and prints the exchange |
| `todo-api` | http://127.0.0.1:7883 | A JSON API for a to-do list: a router in its own module mounted at `/todos`, structs through serde, CORS for a frontend on another port, and tests of every status it answers |
| `handler-threads` | http://127.0.0.1:7884 | A JSON API on a stand-in database that takes 5 ms a query: handlers wait for it on 128 [handler threads](#handler-threads), and `/health` answers at once |
| `spa` | http://127.0.0.1:7885 | A single-page app: pages drawn in the browser at their own addresses, `index.html` for any of them on reload, files that the browser keeps for an hour, and a JSON API |
| `uploads` | http://127.0.0.1:7886 | A page that uploads files, kept in memory, with a larger body limit on one route |
| `webdav` | http://127.0.0.1:7887/webdav/ | A folder as a network drive for Finder, Windows Explorer and Linux file managers, behind the bundled Digest authentication; files of any size go in as streams |
| `stream-relay` | http://127.0.0.1:7888 | An endpoint that passes a body of any size on to a TCP service and streams the service's answer back, both at once, with a built-in service that counts the bytes |

```sh
cargo run -p basic
cargo run -p auth-middleware
cargo run -p websocket-chat
cargo run -p todo-api
cargo run -p handler-threads
cargo run -p spa
cargo run -p uploads
cargo run -p webdav                               # WEBDAV_ROOT, WEBDAV_USER, WEBDAV_PASSWORD
cargo run --release -p stream-relay               # RELAY_TO=host:port sends to another TCP service
cargo run -p http-proxy -- http://127.0.0.1:7878  # in front of basic; --verbose prints headers and bodies
```

Each example has tests that send requests to the app with the test client, without a port:
`cargo test -p basic`. See [Testing your app](#testing-your-app).

The React example needs its frontend built first:

```sh
cd examples/react-ssr
npm install
npm run build
cargo run -p react-ssr
```

The first build of `react-ssr` downloads a prebuilt V8 library.

`webdav` shares `examples/webdav/files` as user `ann` with password `secret`; it prints both at
startup. In Finder choose Go → Connect to Server and enter `http://127.0.0.1:7887/webdav/`; in
Windows Explorer choose Map network drive with the same address, or run
`net use * http://127.0.0.1:7887/webdav/`; on Linux open `webdav://127.0.0.1:7887/webdav/` in
Dolphin, or run `gio mount dav://127.0.0.1:7887/webdav/` in GNOME, which needs gvfs's WebDAV backend.
Windows takes Digest authentication over plain HTTP with no change in its registry, which Basic
would need.

A `PUT` goes into a temporary file next to its target as it arrives, through `handle_requests`,
and takes the target's place once it is whole. So a file can be of any size, and a broken upload
leaves the old file as it was. The other methods pass on with `next.run`, which reads their small
XML bodies as usual:

```sh
curl --digest -u ann:secret -T big.iso http://127.0.0.1:7887/webdav/big.iso
```

In a release build 2 GiB went in at 1.9 GB/s and came back at 2.7 GB/s, while the server took
4 MB of memory. Windows Explorer itself copies files only up to about 50 MB, unless
`FileSizeLimitInBytes` in its registry says otherwise.

`stream-relay` passes a body sent to `/relay` on to a TCP service as it arrives, and streams back
what the service answers. Without `RELAY_TO` it starts its own service on port 7889, which counts
the bytes and sends back a line with the count and the speed every second:

```sh
curl -T big.iso http://127.0.0.1:7888/relay
curl -T - http://127.0.0.1:7888/relay < /dev/zero   # an endless body, until Ctrl+C
```

In a release build 5 GiB from `/dev/zero` passed through at 1.9 GB/s and a 4 GiB file at
3.9 GB/s, while the server took 4 MB of memory. 30 seconds without data from either side close the
connection.

## Dependencies

| Component | Used by | Purpose |
|---|---|---|
| [mio](https://crates.io/crates/mio) 1.2, with libc and log | rexpress | Non-blocking sockets and the epoll event loop |
| [tungstenite](https://crates.io/crates/tungstenite) 0.30 without default features, with bytes, rand and thiserror | rexpress | WebSocket frames, ping and pong, close handshake |
| [serde](https://crates.io/crates/serde) 1, [serde_json](https://crates.io/crates/serde_json) 1, [serde_urlencoded](https://crates.io/crates/serde_urlencoded) 0.7 | rexpress, with the `serde` feature, on by default | Structs to and from JSON and query strings |
| [v8](https://crates.io/crates/v8) 135 | `react-ssr` example | V8 JavaScript engine linked into the server |
| [deno_core_icudata](https://crates.io/crates/deno_core_icudata) 0.74 | `react-ssr` example | ICU data for `Intl` and `toLocaleString` in V8 |
| React 19, react-dom 19 | `react-ssr` example | UI rendered on the server and hydrated in the browser |
| esbuild 0.28, Node.js, npm | `react-ssr` example | Frontend build; the server runs without them |

## Routing

```rust
server.get("/hello", |_req, res| res.text("Hello!"));
server.post("/api/login", login);                         // a function
server.route("/users").get(list_users).post(create_user); // several methods on one path
server.all("/api/echo", echo);                            // any method
server.register_handler("PROPFIND", "/dav", dav);         // a method without a shorthand
server.route("/dav").with(auth).method("MKCOL", mkcol);   // the same on a route, after its middleware
server.get("/users/:id", show_user);                      // a parameter: req.params["id"]
```

- `get`, `post`, `put`, `patch`, `delete`, `head`, `options` and `all` have the names of their
  Express counterparts. `register_handler` takes any other method, and `route(path).method(name,
  handler)` adds one to a route, with the route's middleware and body limit.
- A handler returns nothing, or `rexpress::Result` to use `?`; see [Errors](#errors).
- A route matches the path with or without a trailing slash: `/users` and `/users/` are one
  route. The query string is not part of the path: `/users?page=2` matches `/users`, and the
  query is in `req.query` (the raw text after `?`).
- `req.path` is decoded and normalized before middleware and routing: `%xx` escapes are
  decoded and repeated slashes are collapsed, so `/a%20b` is `/a b` and `//a//b` is `/a/b`. A
  path with a `.` or `..` segment, an encoded `/`, a backslash, a NUL byte, a broken escape or
  invalid UTF-8 gets `400`.
- A handler for one method wins over `all` on the same path.
- `HEAD` is served by the `GET` handler without a body, unless the path has a `head` handler.
- `OPTIONS` goes to the `options` or `all` handler of the path, as in Express. Without one,
  rexpress answers with `204` and an `Allow` header listing the methods of the routes that
  match the path, or with `404` for an unknown path.
- A path that routes match, but not with this method, gets `405` with an `Allow` header. An
  unknown path gets `404`, using `404.html` from the first static directory that has one.
- Routes are case-sensitive: `/Users` does not match `/users`. Express ignores case by default.

### Route parameters

A segment that starts with `:` is a parameter and takes one segment of the path. A last segment
that starts with `*` is a wildcard and takes the rest of the path:

```rust
server.get("/users/:id/posts/:post", |req, res| {
    res.text(format!("post {} of user {}", req.params["post"], req.params["id"]));
});
server.get("/docs/*page", |req, res| {
    res.text(format!("page {}", req.params["page"])); // /docs/guide/install: "guide/install"
});
```

- `req.params["id"]` is a `String`, decoded like `req.path`, and `req.params.get("id")` is an
  `Option<&str>`. A name that the route does not have panics, and the client gets `500`.
- Values are text. Parse them with your own answer for a bad one:

  ```rust
  let id: u32 = req.params["id"].parse().map_err(|_| HttpError::not_found("no such user"))?;
  ```

- The most specific route wins, segment by segment from the left: fixed text, then a
  parameter, then a wildcard. So `/users/me` takes `GET /users/me` before `/users/:id` does,
  whatever the order of registration. In Express the order decides, and `/users/:id` registered
  first takes `/users/me` too.
- A route that matches the path but has no handler for the method leaves the request to the
  next route: with `GET /users/me` and `DELETE /users/:id`, `DELETE /users/me` goes to
  `/users/:id`, as in Express.
- A wildcard takes one segment or more: `/files/*path` does not match `/files`, and `/*path`
  matches every path except `/`.
- Routes without parameters go before [static files](#several-directories), and routes with
  parameters after them, so a catch-all such as `/*path` does not hide the files.
- A middleware of `use_middleware` runs before routing, so `req.params` is empty there. A
  [middleware of one route](#middleware-of-one-route) runs after it and sees them.
- A malformed route panics when it is added, and the message says why: `/users/:id?` (there are
  no optional parameters), `/:file.:ext` (a parameter takes a whole segment), `/files/*path/edit`
  (a wildcard is the last segment).

### Routers

A `Router` holds the routes and middleware of one part of the app, like `express.Router()`. A
module builds it, and `server.mount` puts it under a prefix:

```rust
// src/todos.rs
use rexpress::Router;

pub fn router() -> Router {
    let mut router = Router::new();
    router.route("/").get(list).post(create);       // GET and POST /todos
    router.route("/:id").get(show).delete(remove);  // GET and DELETE /todos/:id
    router
}

// src/lib.rs
server.mount("/todos", todos::router());
```

- A router has the server's methods for routes and middleware: `get`, ..., `all`, `route` with
  [`with`](#middleware-of-one-route), `register_handler`, `use_middleware`, and `mount` for a
  router inside it: `api.mount("/users", users::router())`, then `server.mount("/api", api)`.
- Its paths go after the prefix: `/` is `/todos`, and `/:id` is `/todos/:id`.
- The prefix may have parameters, which the handler gets in `req.params` with its own: after
  `server.mount("/users/:user/posts", posts)`, the router's `/:id` has `req.params["user"]` and
  `req.params["id"]`, as with `mergeParams` in Express.
- `req.path` is the whole path, `/todos/7`, as `req.originalUrl` in Express; there is no
  `req.baseUrl`.
- `use_middleware` on a router takes a prefix under the router's own:
  `router.use_middleware("/", log)` on a router mounted at `/admin` runs for `/admin` and every
  path under it, with a route or not. Such middleware run in the order of the server's
  `use_middleware` and `mount` calls, and need a prefix without parameters; a
  [middleware of one route](#middleware-of-one-route) has no such limit.
- `mount` adds the routes to the server's route table, so a request finds them as fast as a
  route added with `server.get`.
- [examples/todo-api](../examples/todo-api/src/todos.rs) keeps its routes in a router in
  `todos.rs`.

### Shared state

Values that every request needs, such as a database pool or the app's configuration, go into the
app's state, like `app.locals` in Express. `server.set_state(value)` adds one value of each type,
and `req.state::<T>()` reads it in any handler or middleware:

```rust
struct Config {
    greeting: String,
}

server.set_state(Config { greeting: "Hello".to_owned() });

server.get("/hello", |req, res| {
    let config = req.state::<Config>();
    res.text(format!("{}, world", config.greeting));
});
```

- All requests on all worker and handler threads share the value, so data that changes goes
  into a `Mutex` or an atomic inside it, as the users of
  [examples/auth-middleware](../examples/auth-middleware/src/lib.rs) do.
- `req.state::<T>()` returns an `Arc<T>`, so it does not borrow the request: `req.session()` can
  come after it.
- A second `set_state` with the same type replaces the value. Pass the value itself, not an
  `Arc`: rexpress keeps it in one.
- A type that the app did not add panics, and the client gets `500` with the type in the log.
- `ws.state::<T>()` reads the state in a [WebSocket](#websocket) handler.

A closure can also capture what it needs, in an `Arc`, atomics or a `Mutex`.
[examples/todo-api](../examples/todo-api/src/todos.rs) keeps its list in an `Arc<Mutex<...>>`.

```rust
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

let hits = Arc::new(AtomicU64::new(0));
server.get("/hits", move |_req, res| {
    let n = hits.fetch_add(1, Ordering::Relaxed) + 1;
    res.text(format!("{n} hits"));
});
```

## Request

| Field or method | Description |
|---|---|
| `req.method`, `req.path`, `req.query` | Parts of the request line |
| `req.original_url()` | The path and query as the client sent them, before decoding, like `req.originalUrl` in Express: `/a%20b?x=1`, where `req.path` is `/a b` |
| `req.params["id"]`, `req.params.get("id")` | Values of the route's parameters, like `req.params.id` in Express; see [Route parameters](#route-parameters) |
| `req.body`, `req.body_str()` | Body as bytes, or as text (invalid UTF-8 is replaced) |
| `req.header("content-type")` | Header value; the name is case-insensitive. A header sent several times has its values joined with `, `, or `; ` for `Cookie` |
| `req.headers()` | All headers in the order they came, with lowercase names, like `req.headers` in Express |
| `req.cookie("name")` | Cookie value, decoded like `req.cookies.name` after `cookie-parser` in Express: `Ann Smith` for `user=Ann%20Smith` |
| `req.ip()` | Client's address, an `IpAddr`, like `req.ip` in Express; behind nginx see [Behind a proxy](#behind-a-proxy) |
| `req.protocol()`, `req.hostname()` | `http`, and the host name from `Host` without the port, like `req.protocol` and `req.hostname` in Express; a trusted proxy can forward others |
| `req.query_param("next")` | Decoded value of a query string parameter, like `req.query.next` in Express |
| `req.form()` | Body decoded as `application/x-www-form-urlencoded` into a `HashMap<String, String>`, like `express.urlencoded()` |
| `req.json::<T>()`, `req.query_as::<T>()` | Body or query string read into a struct; see [JSON](#json) |
| `req.multipart()` | Fields and files of a `multipart/form-data` body; see [Uploads](#uploads-and-the-body-limit) |
| `req.session()`, `req.existing_session()` | Session of the request, loaded from the store on first use; see [Sessions](#sessions) |
| `req.locals` | Data that the request carries from one middleware layer to the next and to the handler while it is handled, by name and of any type: `req.locals.insert("user", user)`, `req.locals.get::<User>("user")`; see [Middleware](#middleware) |
| `req.state::<T>()` | A value of the app's state, such as a database pool, shared by all requests; see [Shared state](#shared-state) |
| `req.worker()` | Index of the worker thread that took the connection, also when the handler runs on a [handler thread](#handler-threads) |

```rust
server.post("/api/hello", |req, res| {
    let name = req.form().remove("name").unwrap_or_else(|| "stranger".to_owned());
    let agent = req.header("user-agent").unwrap_or("no user agent");
    res.text(format!("Hello, {name}! Your browser: {agent}"));
});
```

## Response

The handler gets `res`, a response with status `200` and no body, and fills it in:

| Method | What it does |
|---|---|
| `res.status(code)` | Sets the status |
| `res.status_code()` | Reads the status, for example in a middleware after `next.run` |
| `res.content_type(value)` | Sets `Content-Type` |
| `res.set_header(name, value)`, `res.remove_header(name)`, `res.header(name)` | Set, remove or read a header, like `res.set` and `res.get` in Express. `Content-Type` is the same as `res.content_type` |
| `res.append_header(name, value)` | Adds a header next to those with the same name, like `res.append` in Express: two `Set-Cookie` headers send two cookies |
| `res.cookie(name, value)`, `res.clear_cookie(name)` | Set or remove a cookie, like `res.cookie` and `res.clearCookie` in Express; see [Cookies](#cookies) |
| `res.send(body)` | Sends a string, a `Vec<u8>` buffer, a `&[u8]` slice or a byte array such as `b"..."`; unless a content type is set, strings go as `text/html` and bytes as `application/octet-stream` |
| `res.text(body)`, `res.html(body)` | Send a string as `text/plain` or `text/html` |
| `res.json(&value)`, `res.json_text(text)` | Send a struct or any other `Serialize` value as JSON, or ready JSON text; see [JSON](#json) |
| `res.send_file(path)` | Sends the file at `path` with a `Content-Type` from its extension, `ETag`, `Last-Modified`, `Range` support and gzip; returns `io::Result<()>` |
| `res.stream(chunks)` | Sends a body from an iterator of strings or byte vectors; the iterator must be `Send` |
| `res.redirect(location)` | Sends `303 See Other` with a `Location` header and no body; see [Redirects](#redirects) |
| `res.redirect_with(status, location)` | The same with another status, like `res.redirect(301, url)` in Express |

`status`, `content_type`, `set_header`, `append_header` and `remove_header` return `res`, so
calls chain: `res.status(201).json(&todo)`. A handler that sets no body sends the status with an
empty body.

rexpress writes `Content-Length` or `Transfer-Encoding`, `Connection` and `Keep-Alive` itself, from
the body and the connection, and does not send an app's values for them. `Connection: close` from
an app closes the connection after the response, and an app's `Content-Length` goes out in the
answer to `HEAD` that has no body, as a proxy needs. rexpress also writes `Date` and
`Server: rexpress`, unless the app sets its own.

```rust
server.get("/users.csv", |_req, res| {
    res.content_type("text/csv; charset=utf-8")
        .set_header("Content-Disposition", "attachment; filename=\"users.csv\"")
        .send("id,name\n1,alice\n2,bob\n");
});

server.get("/buffer", |_req, res| res.send(vec![0u8, 1, 2, 3]));

server.get("/array", |_req, res| res.send(b"raw bytes"));

server.get("/report", |_req, res| {
    if let Err(e) = res.send_file("reports/latest.pdf") {
        res.status(404).text(format!("No report: {e}"));
    }
});
```

A streamed body is produced while the client reads it and is sent with chunked encoding over
HTTP/1.1:

```rust
server.get("/numbers", |_req, res| {
    let lines = (1..=10_000).map(|n| format!("{{\"n\":{n}}}\n"));
    res.content_type("application/x-ndjson").stream(lines);
});
```

`200` responses with a `text/*`, JSON, JavaScript, XML or SVG content type are compressed with
gzip when the client accepts it and the body is 512 bytes to 16 MiB (files sent with
`res.send_file` or from a static directory: up to 1 MiB), unless the response already has
`Content-Encoding` or gzip does not make it smaller. Streamed bodies are sent as they are.

### Cookies

`res.cookie(name, value)` sets a cookie with `Path=/`, like `res.cookie` in Express. The options
are methods that chain:

```rust
use rexpress::SameSite;

server.post("/theme", |req, res| {
    let theme = req.body_str().into_owned();
    res.cookie("theme", &theme).max_age(365 * 24 * 60 * 60).same_site(SameSite::Lax);
    res.text(format!("Theme: {theme}"));
});

server.get("/theme", |req, res| res.text(req.cookie("theme").unwrap_or("light")));

server.post("/theme/reset", |_req, res| {
    res.clear_cookie("theme");
});
```

| Method | Attribute |
|---|---|
| `.max_age(secs)` | `Max-Age`: how long the browser keeps the cookie, in seconds (`maxAge` in Express is in milliseconds). Without it the cookie lasts until the browser closes |
| `.path("/admin")` | `Path`: only requests under this path get the cookie; `/` by default |
| `.domain("example.com")` | `Domain`: subdomains get the cookie too |
| `.http_only()` | `HttpOnly`: JavaScript in the page cannot read the cookie |
| `.secure()` | `Secure`: the cookie goes only over HTTPS |
| `.same_site(SameSite::Lax)` | `SameSite`: `Strict`, `Lax` or `None`; browsers accept `None` only with `.secure()` |

- The value is percent-encoded like `encodeURIComponent`, as Express does it, so any text goes
  through: `Ann Smith` goes as `Ann%20Smith`, and `req.cookie("user")` decodes it back.
- `res.clear_cookie(name)` sends the cookie empty with `Max-Age=0`. A cookie set with `.path()`
  or `.domain()` is removed with the same ones.
- A cookie name with a space or another character that a name may not have, or `;` in a path or a
  domain, panics, and the client gets `500`.
- There are no signed cookies, like those of `cookie-parser` with a secret. Data that the client
  must not change belongs in the [session](#sessions).

### Redirects

`res.redirect(location)` sends `303 See Other` with a `Location` header and an empty body.
`res.redirect_with(status, location)` sends another status, like `res.redirect(301, url)` in
Express:

```rust
server.get("/old", |_req, res| res.redirect_with(301, "/new"));

server.post("/settings", |req, res| {
    let theme = req.form().remove("theme").unwrap_or_default();
    res.cookie("theme", &theme);
    res.redirect("/settings"); // the browser loads the page again with GET
});
```

| Status | When |
|---|---|
| `301` or `308` | The address moved for good: browsers and search engines remember the new one |
| `302` or `307` | The address is elsewhere for a while |
| `303` | After a form `POST`: the browser loads the next page with `GET` |
| `307` or `308` | The method and the body must stay, as for an API that takes `POST` or `PUT` |

- `res.redirect` sends `303`, not `302` as in Express. After a form `POST`, the browser must load
  the next page with `GET`, and `303 See Other` means exactly that. `302 Found` leaves the method
  to the client: browsers turn a `POST` into `GET`, but repeat a `PUT` or a `DELETE` from `fetch`
  at the new address. `301` also turns a `POST` into `GET`, so an API that moved needs `308`.
- `res.redirect_with` takes `301`, `302`, `303`, `307` and `308`, the statuses that browsers
  follow. Another status, such as `200` or `304`, panics, and the client gets `500`.

## Middleware

A middleware is a closure `|req, res, next|` registered for a path prefix, like `app.use` in
Express:

```rust
use rexpress::{Next, Request, Response};

struct User {
    login: String,
}

fn require_login(req: &mut Request, res: &mut Response, next: Next<'_>) {
    let login = req
        .existing_session()
        .ok()
        .flatten()
        .and_then(|session| session.get("login").map(str::to_owned));
    match login {
        Some(login) => {
            req.locals.insert("user", User { login });
            next.run(req, res);
        }
        None => res.redirect("/login"),
    }
}

server.use_middleware("/account", require_login);

server.get("/account/index", |req, res| {
    let login = req.locals.get::<User>("user").map_or("", |user| user.login.as_str());
    res.text(format!("Hello, {login}"));
});
```

- The prefix matches whole path segments: `/account` and `/account/` match `/account` and
  `/account/index`, but not `/accounts`. The prefix `/` matches every request.
- The prefix is matched against the normalized `req.path`, the same path that routing and
  static files use, so `/%61ccount/index` or `//account//index` cannot skip a middleware on
  `/account`.
- Middleware runs in the order of `use_middleware` calls, for every request that matches its
  prefix: handlers, static files, `OPTIONS`, `404` and `405`.
- `next.run(req, res)` passes the request on to the next matching middleware and finally to
  the route. A middleware that does not call it ends the request with what it put into `res`.
- `req.locals` stores and passes data between the middleware layers while the request is
  handled, like `res.locals` in Express: a middleware puts in what it found, such as the login,
  and the middleware after it and the handler read it, and so does the middleware around them
  after `next.run`. Each request has its own `req.locals`, which is dropped after the response.
- A value in `req.locals` may be a string, a number or a struct: anything that can go to
  another thread, because with [handler threads](#handler-threads) the request moves to one.
  `req.locals.get::<User>("user")` gives `Option<&User>`, and `get_mut` lets a later layer change
  the value. A name holds one value, and a string literal is kept as a `String`. Asking for a
  value with another type than it has panics, and the client gets `500`.
- Code after `next.run` runs after the handler, with the final response in `res`: `304`,
  `206` and gzip are already applied, so `res.status_code()` is the status the client gets:

```rust
use std::time::Instant;

server.use_middleware("/", |req, res, next| {
    let started = Instant::now();
    next.run(req, res);
    eprintln!("{} {} -> {} in {:?}", req.method, req.path, res.status_code(), started.elapsed());
});
```

  A ready one is [`logger()`](#logger).

- Headers that a middleware sets before `next.run` stay on the response, including on the
  `404` and `405` responses of rexpress and on error answers.
- A middleware returns nothing, or `rexpress::Result` like a handler.
  `return Err(HttpError::unauthorized("log in first"))` ends the request with that error.
- An error or a panic in a middleware or a handler is answered right where it happens, as
  described in [Errors](#errors). The middleware around it goes on after `next.run`, with the
  error status in `res`, so the middleware above that prints each request prints `401` or `500`.
- [`examples/auth-middleware`](../examples/auth-middleware/src/lib.rs) is a complete example: a
  middleware on the account routes sends visitors to the login form and answers `401` to API
  calls, and the handlers use the user it puts into `req.locals`.

### Middleware of one route

`route(path).with(middleware)` puts a middleware on the handlers of one route, like
`app.get("/admin", requireLogin, adminPage)` in Express. It runs only for the requests that the
route takes, so the login form next to the account pages needs no exception in it:

```rust
server.route("/account/login").get(login_page).post(login);
server.route("/account/index").with(require_login).get(account_page);
server.route("/account/name").with(require_login).post(change_name);
```

- `with` applies to the handlers added after it, and several `with` run in the order they were
  added:

  ```rust
  server
      .route("/report")
      .get(show_report)    // anyone reads the report
      .with(require_login)
      .put(save_report);   // require_login, then save_report

  server
      .route("/settings")
      .with(require_login)
      .get(show_settings)  // require_login
      .with(require_admin)
      .put(save_settings); // require_login, then require_admin
  ```

  When `require_login` answers itself, such as with `401`, `save_report` does not run. In Express
  `app.route("/report").get(showReport).all(requireLogin).put(saveReport)` works the same way:
  the handlers run in order, and `GET` ends in `showReport` before `requireLogin`.
- It works as a middleware of `use_middleware` does: it calls `next.run(req, res)` or answers
  itself, and returns nothing or `rexpress::Result`. It runs after those, before the handler.
- It sees `req.params`, so it can load what the route names, as in
  `route("/todos/:id").with(load_todo)`.
- `HEAD` runs the middleware of `get`. `OPTIONS` without its own handler, `404` and `405` do not
  reach it.
- A route of a [router](#routers) keeps its middleware when the router is mounted.

### Bundled middleware

`rexpress::middleware` has the middleware that most apps need, the ones Express apps take from
npm:

```rust
use rexpress::middleware::{BasicAuth, Cors, basic_auth, cors, logger, rate_limit, security_headers};

server.use_middleware("/", logger());
server.use_middleware("/", security_headers());
server.use_middleware("/api", cors(Cors::new().origin("https://app.example.com")));
server.use_middleware("/api", rate_limit(100, 60));
server.use_middleware("/admin", basic_auth(BasicAuth::new("Admin").user("ann", "secret")));
```

| Express | rexpress |
|---|---|
| `app.use(morgan("dev"))` | `server.use_middleware("/", logger())` |
| `app.use(helmet())` | `server.use_middleware("/", security_headers())` |
| `app.use(helmet.hsts({ maxAge: 31536000 }))` | `server.use_middleware("/", hsts(365 * 24 * 60 * 60))` |
| `app.use(helmet.contentSecurityPolicy(...))` | `server.use_middleware("/", content_security_policy("default-src 'self'"))` |
| `app.use(cors())` | `server.use_middleware("/", cors(Cors::new()))` |
| `app.use(cors({ origin: "https://app.example.com", credentials: true }))` | `server.use_middleware("/", cors(Cors::new().origin("https://app.example.com").credentials()))` |
| `app.use(cors({ exposedHeaders: ["Location"], maxAge: 600 }))` | `server.use_middleware("/", cors(Cors::new().expose(&["Location"]).max_age(600)))` |
| `app.use(rateLimit({ windowMs: 60_000, limit: 100 }))` | `server.use_middleware("/", rate_limit(100, 60))` |
| `app.use(basicAuth({ users: { ann: "secret" }, challenge: true, realm: "Admin" }))` | `server.use_middleware("/", basic_auth(BasicAuth::new("Admin").user("ann", "secret")))` |
| `app.use(basicAuth({ authorizer: (user, password) => check(user, password) }))` | `server.use_middleware("/", basic_auth(BasicAuth::new("Admin").check(check)))` |
| `app.use(authConnect(auth.digest({ realm: "Files", file: "users.htdigest" })))` from `http-auth` | `server.use_middleware("/", digest_auth(DigestAuth::new("Files").user("ann", "secret")))`; see [Digest authentication](#digest-authentication) |

They are ordinary middleware: each goes on a path prefix with `use_middleware`, or on one route
with `with`, and they run in the order of the calls.

#### Logger

`logger()` prints one line for each request to stderr, when the response is ready:

```text
[w3] GET /account/index -> 200 in 0.42 ms
[w0] POST /account/login -> 429 in 0.03 ms
```

- The line has the worker, the method, the path without the query string, the status that the
  client gets, and the time the server spent on the request.
- Add it first. Then it also times the middleware after it and prints the answers they give,
  such as `401` from a login check or `429` from `rate_limit`.

#### Security headers

`security_headers()` puts three headers on every response, as `helmet` does:

| Header | What it does |
|---|---|
| `X-Content-Type-Options: nosniff` | The browser takes the `Content-Type` as it is and does not guess another one, so an uploaded text file never runs as a script |
| `X-Frame-Options: SAMEORIGIN` | Only pages of the same site can show the page in a frame, so another site cannot hide it under its own buttons |
| `Referrer-Policy: no-referrer` | Links to other sites do not tell them which page the user came from |

Two more headers are separate, because each needs a decision about the site:

```rust
use rexpress::middleware::{content_security_policy, hsts};

server.use_middleware("/", hsts(365 * 24 * 60 * 60));
server.use_middleware("/", content_security_policy("default-src 'self'"));
```

- `hsts(secs)` sends `Strict-Transport-Security: max-age=secs`. A browser that got it over
  HTTPS goes to the site only over HTTPS until then. Add it when the site works over HTTPS,
  which nginx or another proxy in front usually provides (see [Behind a proxy](#behind-a-proxy)).
- `content_security_policy(policy)` sends the policy as it is. `default-src 'self'` lets the
  page load scripts, styles and images only from its own site, and stops `<script>` and `style`
  written inside the page. `helmet` sends a policy like it by default; here it is separate,
  because pages with `<script>` inside, as in the examples, would stop working.
- The headers are set before the handler runs, so a handler can change one for its page with
  `res.set_header("X-Frame-Options", "DENY")`. Static files, `404` and error answers get them
  too.

#### CORS

A page from one site, such as `https://app.example.com`, can call an API on another one, such
as `https://api.example.com`, only if the API allows it with CORS headers. `cors(options)` sends
them:

```rust
server.use_middleware("/api", cors(Cors::new()));
```

```rust
let frontend = Cors::new().origin("https://app.example.com").origin("http://localhost:5173");
server.use_middleware("/api", cors(frontend.credentials()));
```

- `Cors::new()` allows every site with `Access-Control-Allow-Origin: *`, as `cors()` does in
  Express.
- `.origin(origin)` allows one site, and can be repeated. A request from a site in the list gets
  `Access-Control-Allow-Origin` with its origin. A request from another site gets no CORS headers,
  so the browser does not let that page read the answer. These responses have `Vary: Origin`, so
  a cache keeps them apart.
- `.credentials()` lets the page send its cookies, with `fetch(url, { credentials: "include" })`,
  and read the answer: `Access-Control-Allow-Credentials: true`. It needs a list of origins:
  `cors(Cors::new().credentials())` panics at startup, because it would let every site act with
  the user's cookies.
- Before some requests, such as a `PUT`, a `DELETE` or a `POST` with JSON, the browser asks for
  permission with an `OPTIONS` request, the preflight. `cors` answers it itself with `204`. The
  methods it allows are `GET, HEAD, PUT, PATCH, POST, DELETE`, or the list of
  `.methods(&["GET", "POST"])`. The headers it allows are those the browser asks for, or the
  list of `.headers(&["Content-Type"])`.
- `.max_age(secs)` lets the browser keep the answer to the preflight for `secs` seconds with
  `Access-Control-Max-Age`, so it does not ask again before each such request. Without it the
  browser keeps the answer for 5 seconds. A handler cannot set this header, because the
  preflight does not reach it.
- From an answer to another site, a page can read only `Cache-Control`, `Content-Language`,
  `Content-Length`, `Content-Type`, `Expires`, `Last-Modified` and `Pragma`.
  `.expose(&["Location", "X-Total-Count"])` lets it read more headers with
  `Access-Control-Expose-Headers`, such as the `Location` of a new todo after `201`. A handler
  can also do it for its own answer:
  `res.set_header("Access-Control-Expose-Headers", "X-Total-Count")`.
- The [todo-api](../examples/todo-api/src/lib.rs) example lets a frontend on
  `http://localhost:5173`, the Vite dev server, call its API and read the `Location` of a new
  todo:

  ```rust
  let frontend = Cors::new().origin("http://localhost:5173").expose(&["Location"]).max_age(600);
  server.use_middleware("/todos", cors(frontend));
  ```

#### Rate limit

`rate_limit(limit, window_secs)` lets a client make `limit` requests in `window_secs` seconds,
like `express-rate-limit`:

```rust
server.use_middleware("/api", rate_limit(100, 60));
server.route("/account/login").get(login_page).with(rate_limit(5, 60)).post(login);
```

- A client is an address, `req.ip()`. Behind a proxy, set the
  [trusted proxies](#behind-a-proxy), or every client has the proxy's address and they share one
  count.
- The window starts with the first request of the client and lasts `window_secs`, and then the
  count starts again.
- Each answer has `RateLimit-Limit`, `RateLimit-Remaining` and `RateLimit-Reset`, the seconds
  until the window ends. A request over the limit gets `429` with `Retry-After` and
  `{"error":"too many requests"}`, and the handler does not run.
- Each `rate_limit` counts for itself: above, the login form allows 5 tries a minute, apart from
  the 100 requests of `/api`, and only `POST` counts, since `with` comes after `get`.
- The counts are kept in memory, shared by the workers, and start from zero when the server
  restarts. Several servers behind a load balancer count each for itself.
- `rate_limit(0, 60)` and `rate_limit(100, 0)` panic at startup.

#### Basic authentication

`basic_auth(BasicAuth::new(realm))` lets in only the users it knows, like `express-basic-auth`:

```rust
server.use_middleware("/admin", basic_auth(BasicAuth::new("Admin").user("ann", "secret")));
server.use_middleware("/files", basic_auth(BasicAuth::new("Files").check(|user, password| verify(user, password))));
server.get("/admin", |req, res| res.text(format!("Hello, {}", req.locals.get::<String>("user").unwrap())));
```

- A request without the `Authorization: Basic ...` header, or with a wrong user or password,
  gets `401` with `WWW-Authenticate: Basic realm="Admin", charset="UTF-8"` and
  `{"error":"unauthorized"}`, and the handler does not run. A browser or Finder then asks for
  the user and the password.
- `.user(name, password)` adds a user; passwords are compared in constant time, so the time of an
  answer does not tell how much of a password was right. `.check(f)` asks your code about the
  users it does not list, for example a database with password hashes.
- After a success the user name is in `req.locals`, `req.locals.get::<String>("user")`.
- The password travels in every request, only encoded, so use HTTPS outside a local network, or
  [Digest authentication](#digest-authentication), which keeps the password off the network.
  Put `cors` before `basic_auth`: a browser's preflight comes without the password.
- `BasicAuth::new("Admin")` without a user or a check panics at startup.

#### Digest authentication

`digest_auth(DigestAuth::new(realm))` asks for a user and a password as `basic_auth` does, but the
password does not travel over the network: the client sends a hash of it, mixed with a number
that the server gave it for this request. In Node this is the `http-auth` package:

```rust
server.use_middleware("/files", digest_auth(DigestAuth::new("Files").user("ann", "secret")));

let users = DigestAuth::new("WebDAV").user_hash("ann", "8aa1ad1cc43b6fd137b23d8d1fabe8e8");
server.use_middleware("/webdav", digest_auth(users));
```

| Express | rexpress |
|---|---|
| `app.use(authConnect(auth.digest({ realm: "Files", file: "users.htdigest" })))` | `server.use_middleware("/", digest_auth(DigestAuth::new("Files").user_hash("ann", hash)))`, one call for each line of the file |

- A request without the `Authorization: Digest ...` header, or with a wrong user or password,
  gets `401` with `WWW-Authenticate: Digest realm="Files", nonce="...", algorithm=MD5, qop="auth"`
  and `{"error":"unauthorized"}`. A browser, Finder, Windows Explorer or `curl --digest` then
  signs the request with the password and sends it again.
- `.user(name, password)` keeps only the hash of the password. `.user_hash(name, hash)` takes the
  hash itself, `md5("name:realm:password")` in hex as Apache's `htdigest` writes it, so the
  password is not in the code or in the settings. The realm is part of the hash, so another
  realm needs new hashes.
- A signature counts once and only for its own method and path: a request sent again, or sent to
  another path, gets `401`. The server signs its numbers with a key of its own and keeps nothing
  for clients it has not let in. A number works for 5 minutes; after that, or after a restart of
  the server, the `401` says `stale=true`, and the client signs again without asking for the
  password.
- The signature covers the method and the path, not the body, so under
  [`handle_requests`](#streams) a wrong password gets `401` before the body is read. The hash is
  MD5, which is what Windows, Finder, browsers and curl send.
- Someone who sees the traffic can still try passwords against a signature, and sees the
  bodies, so use HTTPS outside a local network.
- After a success the user name is in `req.locals`, `req.locals.get::<String>("user")`.
- In tests, `.digest_auth(user, password)` answers the `401` as a browser does:
  `client.get("/files").digest_auth("ann", "secret").send()`.
- `DigestAuth::new("Files")` without a user, or `.user_hash` with anything but 32 hex digits,
  panics at startup.
- [examples/webdav](../examples/webdav/src/lib.rs) puts a shared folder behind `digest_auth`.

## Errors

A handler that can fail returns `rexpress::Result`, which is `Result<(), HttpError>`, and uses
`?`. For a failure that the client should hear about, it returns an `HttpError` with a status:

```rust
use std::fs;
use rexpress::{HttpError, Request, Response};

fn report(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let Some(name) = req.query_param("name") else {
        return Err(HttpError::bad_request("name is missing"));
    };
    if !name.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(HttpError::not_found("no such report"));
    }
    let text = fs::read_to_string(format!("reports/{name}.txt"))?;
    res.text(text);
    Ok(())
}

server.get("/report", report);
```

- The client gets the status of an `HttpError` and its message as JSON:
  `{"error":"name is missing"}` with `400`. `bad_request`, `unauthorized`, `forbidden`,
  `not_found`, `conflict` and `unprocessable` give `400`, `401`, `403`, `404`, `409` and `422`;
  `HttpError::new(503, "try again later")` gives any status.
- `?` turns any other error, here an `io::Error` from `read_to_string`, into a `500`. The
  client gets `{"error":"internal server error"}`, and the server prints the method, the path
  and the error itself to stderr, its console:
  `GET /report -> 500: No such file or directory (os error 2)`. The client does not see this.
- A panic in a handler or a middleware is a `500` error too, and the worker keeps running.
- Only errors with a `5xx` status are printed; `4xx` errors are not.
- Headers set before the error stay on the answer.
- In a closure `?` works the same way, and the closure ends with `Ok(())`:

  ```rust
  server.get("/double", |req, res| {
      let n: u64 = req.query_param("n").unwrap_or_default().parse()?;
      res.text((n * 2).to_string());
      Ok(())
  });
  ```

`server.on_error` builds the error answers in its own way, like error middleware
`(err, req, res, next)` in Express. A panic comes to it as a `500` error:

```rust
use rexpress::html_escape;

server.on_error(|err, req, res| {
    if err.status() >= 500 {
        eprintln!("{} {} -> {}: {err}", req.method, req.path, err.status());
    }
    res.status(err.status()).html(format!("<h1>{}</h1>", html_escape(err.message())));
});
```

- `err.status()` and `err.message()` are what the client may see: for an error from `?`, they
  are `500` and `internal server error`. `err` itself prints the original error, and
  `err.cause()` returns it, for example for `downcast_ref::<io::Error>()`.
- If `on_error` panics, the client gets the plain `500` JSON answer.

## WebSocket

`register_websocket` opens a WebSocket endpoint on a path of the same server and port:

```rust
use rexpress::websocket::{Event, Message};

server.register_websocket("/ws", |ws, event| match event {
    Event::Open => ws.send("welcome"),
    Event::Message(Message::Text(text)) => ws.broadcast(format!("{}: {text}", ws.id())),
    Event::Message(Message::Binary(bytes)) => ws.send(bytes),
    Event::Close => ws.broadcast(format!("{} left", ws.id())),
});
```

In the browser:

```js
const socket = new WebSocket(`ws://${location.host}/ws`);
socket.addEventListener("message", (event) => console.log(event.data));
socket.send("hello");
```

- The closure gets every event of a connection: `Event::Open`, `Event::Message` with
  `Message::Text(String)` or `Message::Binary(Vec<u8>)`, and `Event::Close` exactly once when
  the connection ends for any reason.
- `ws.send(message)` sends to this connection, `ws.broadcast(message)` to every connection on
  the same path in all workers, including this one. `send` and `broadcast` take a `&str`, a
  `String`, a `Vec<u8>` or a `&[u8]`; messages sent to a closed connection are dropped.
- `ws.close()` closes the connection, `ws.id()` is a number unique within the server, and
  `ws.path()` is the endpoint path.
- A path without `register_websocket` is not a WebSocket endpoint, and nothing runs for
  WebSocket on it.

The connection starts as an HTTP `GET` request, so middleware on the path runs before the
socket opens. It can refuse the request, and the values it puts into `req.locals` are available
as `ws.locals()`:

```rust
use rexpress::websocket::Event;

server.use_middleware("/ws", |req, res, next| {
    let login = req
        .existing_session()
        .ok()
        .flatten()
        .and_then(|session| session.get("login").map(str::to_owned));
    match login {
        Some(login) => {
            req.locals.insert("login", login);
            next.run(req, res);
        }
        None => res.status(401).text("Log in first"),
    }
});

server.register_websocket("/ws", |ws, event| {
    if event == Event::Open {
        let login = ws.locals().get::<String>("login").cloned().unwrap_or_default();
        ws.send(format!("Hello, {login}"));
    }
});
```

- A plain request to a WebSocket path gets `426 Upgrade Required`, a method other than `GET`
  gets `405`.
- Messages and frames are limited to 1 MiB; a larger message closes the connection with code
  `1009`.
- rexpress sends a ping after 30 seconds without data from the client and closes the
  connection if nothing arrives within the next 30 seconds. A client that does not read and
  lets more than 16 MiB of outgoing data pile up is disconnected.
- On Ctrl+C or SIGTERM open connections get a close frame with code `1001` and the server waits
  for the clients to answer, no longer than the shutdown timeout.
- The closure runs on the worker's event loop like an HTTP handler; a panic in it closes the
  connection with code `1011`.
- [`examples/websocket-chat`](../examples/websocket-chat/src/lib.rs) is a complete chat with a
  browser page. The page opens `/chat?name=Ann`, a middleware checks the name and puts it into
  `req.locals`, and the socket reads it with `ws.locals()`; without a name the socket does not
  open and the browser gets `400`.

`ws.send` reaches only the connection whose closure runs. To send to a connection at any moment,
from another socket, an HTTP handler or a thread of the app, keep its `ws.id()` and pass it to
the handle that `server.sockets()` returns. Here a user logged in by the middleware above writes
`ann hello`, and the message goes to Ann:

```rust
use std::{collections::HashMap, sync::{Arc, Mutex}};
use rexpress::websocket::{Event, Message};

let sockets = server.sockets();
let logins: Arc<Mutex<HashMap<String, u64>>> = Arc::default();

server.register_websocket("/ws", move |ws, event| {
    let login = ws.locals().get::<String>("login").cloned().unwrap_or_default();
    match event {
        Event::Open => {
            logins.lock().unwrap().insert(login, ws.id());
        }
        Event::Message(Message::Text(text)) => {
            let Some((to, text)) = text.split_once(' ') else { return };
            let id = logins.lock().unwrap().get(to).copied();
            if !id.is_some_and(|id| sockets.send(id, format!("{login}: {text}"))) {
                ws.send(format!("{to} is not here"));
            }
        }
        Event::Message(Message::Binary(_)) => {}
        Event::Close => {
            let mut logins = logins.lock().unwrap();
            if logins.get(&login) == Some(&ws.id()) {
                logins.remove(&login);
            }
        }
    }
});
```

- `server.sockets()` gives a handle that can be cloned and moved to any thread.
- `sockets.send(id, message)` and `sockets.close(id)` return whether the connection was open.
  `send` takes the same types as `ws.send`.
- The message is queued to the worker that owns the connection and written on its next turn;
  the call does not wait for it.
- Messages through the handle and `ws.broadcast` keep their order; `ws.send` goes at once.
- `close` sends the close code `1000`, and the closure gets `Event::Close` once.
- Before the start, after the stop and under the test client both return `false`.
- The app keeps its own map from users to ids; rexpress knows only the ids. On `Close` remove an
  entry only if the id is still this socket's, as the example does, because the same user may
  already have connected again.
- To reach the handle from handlers registered elsewhere, put it into
  [shared state](#shared-state): `server.set_state(server.sockets())`, then
  `req.state::<Sockets>()`.

## JSON

Requests and answers are structs, read and written by [serde](https://serde.rs) with the `serde`
feature, which is on by default. The app needs serde for `derive`:
`serde = { version = "1", features = ["derive"] }`.

```rust
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct Todo {
    id: u64,
    title: String,
    done: bool,
}

#[derive(Deserialize)]
struct NewTodo {
    title: String,
}

#[derive(Deserialize)]
struct Filter {
    done: Option<bool>, // ?done=true, or no done at all
}

server.post("/todos", |req, res| {
    let new: NewTodo = req.json()?; // a bad body ends the handler here, and the client gets 400 or 415
    res.status(201).json(&Todo { id: 1, title: new.title, done: false });
    Ok(())
});

server.get("/todos", |req, res| {
    let filter: Filter = req.query_as()?; // ?done=maybe ends the handler here with 400
    let todos: Vec<Todo> = load_todos(filter.done);
    res.json(&todos);
    Ok(())
});
```

| Express | rexpress |
|---|---|
| `res.json(todo)` | `res.json(&todo)`: a struct, a vector, a map, any `Serialize` value |
| `res.type("json").send(text)` | `res.json_text(text)`: ready JSON text, as it is |
| `express.json()`, then `req.body` | `let todo: NewTodo = req.json()?;` |
| `req.query` | `let filter: Filter = req.query_as()?;` |

`req.json()` returns `Result<T, HttpError>`: the struct, or an error with a status and the
reason. With `?` the handler ends at the error, and rexpress answers the client with its status,
as for any [error](#errors). For the handlers above:

| Request | Answer |
|---|---|
| `POST /todos`, `{"title":"Buy milk"}` with `Content-Type: application/json` | `201` and the new todo |
| `POST /todos`, `{title` | `400` `{"error":"invalid JSON body: key must be a string at line 1 column 2"}` |
| `POST /todos`, `{}` | `400` ``{"error":"invalid JSON body: missing field `title` at line 1 column 2"}`` |
| `POST /todos`, a form `title=x` | `415` `{"error":"expected a JSON body with Content-Type: application/json"}` |
| `GET /todos?done=maybe` | `400` ``{"error":"invalid query string: provided string was not `true` or `false`"}`` |

`application/json` may have parameters, such as `; charset=utf-8`, and other `+json` types, such
as `application/merge-patch+json`, are JSON too.

To answer in your own way, take the `Result` apart with `match` in place of `?`:

```rust
server.post("/todos", |req, res| match req.json::<NewTodo>() {
    Ok(new) => res.status(201).json(&Todo { id: 1, title: new.title, done: false }),
    Err(err) => res.status(err.status()).text(err.message()), // 400 or 415, and the reason
});
```

[`server.on_error`](#errors) changes the answer to these errors for every handler at once.

- `res.json` takes a reference, `&todo`, so the value stays with the handler.
- Text is `Serialize` too, as a JSON string: `res.json("{\"ok\":true}")` sends
  `"{\"ok\":true}"` in quotes. Ready JSON text goes with `res.json_text(r#"{"ok":true}"#)`.
- A value that serde cannot turn into JSON, such as a map with keys that are not strings, is a
  bug in the handler: `res.json` panics, and the client gets `500`.
- [examples/todo-api](../examples/todo-api/src/todos.rs) is a whole API with structs in and out.

Without serde, with `default-features = false`, there are `res.json_text` and the small
`rexpress::json` module:

- `json::parse(text)` returns `Result<Value, String>`
- `Value` is `Null`, `Bool`, `Number(f64)`, `String`, `Array` or `Object(BTreeMap)`, with the
  helpers `get`, `as_str`, `as_f64` and `as_object`
- `value.to_string()` serializes a value; with serde, `res.json(&value)` sends it too
- `json::escape(text)` escapes text for use inside a JSON string

```rust
use std::collections::BTreeMap;
use rexpress::json::Value;

server.get("/api/items", |_req, res| {
    let body = Value::Object(BTreeMap::from([
        ("ok".to_owned(), Value::Bool(true)),
        ("items".to_owned(), Value::Array(vec![Value::Number(1.0), Value::Number(2.0)])),
    ]));
    res.json_text(body.to_string());
});
```

## Uploads and the body limit

A form with `enctype="multipart/form-data"` sends its text fields and its files in one body.
`req.multipart()` reads it, as [multer](https://www.npmjs.com/package/multer) does in Express. A
body is limited to 1 MiB, and `route(path).max_body_size(bytes)` gives a route a limit of its
own:

```rust
server.route("/photos").max_body_size(20 * 1024 * 1024).post(|req, res| {
    let form = req.multipart()?;
    let title = form.field("title").unwrap_or("untitled");
    let photo = form.file("photo").ok_or_else(|| HttpError::bad_request("choose a photo"))?;
    res.text(format!("{title}: {} {} {} bytes", photo.file_name, photo.content_type, photo.bytes.len()));
    Ok(())
});
```

| Express | rexpress |
|---|---|
| `app.use(express.json({ limit: "10mb" }))` | `server.set_max_body_size(10 * 1024 * 1024)`, for every route |
| `multer({ limits: { fileSize: 20 * 1024 * 1024 } })` | `server.route("/photos").max_body_size(20 * 1024 * 1024)` |
| `upload.single("photo")`, then `req.file` | `let form = req.multipart()?;`, then `form.file("photo")` |
| `upload.array("photos")`, then `req.files` | `form.files`: all files in the order they came, each with its `field` |
| `req.body.title` | `form.field("title")`, and `form.fields` with all of them |
| `file.originalname`, `file.mimetype`, `file.buffer` | `file.file_name`, `file.content_type`, `file.bytes` |

- A body over the limit gets `413` before any middleware or handler runs: at once when its
  `Content-Length` is over it, or as soon as a chunked body passes it. A client that sends
  `Expect: 100-continue`, as curl does with a large file, gets the `413` before it sends the body.
- `server.set_max_body_size(bytes)` sets the limit for the whole server, 1 MiB by default.
  `max_body_size` on a route sets a larger or a smaller one for the handlers that the route adds
  after it, as [`with`](#middleware-of-one-route) does for middleware, and a router keeps it when
  it is mounted. The limit is for the whole body, not for each file as multer's `fileSize` is.
  Express's `"20mb"` is `20 * 1024 * 1024` bytes here.
- The whole body is read into memory before middleware run, so a login check in a middleware does
  not keep a large upload from being read. Give a large limit only to the routes that need it, or
  read a large body piece by piece under [`handle_requests`](#streams), after the login check.
  `req.multipart()` copies the files out of `req.body`, so an upload takes about twice its size in
  memory until the handler returns.
- `req.multipart()` returns `Result<Multipart, HttpError>`, as [`req.json()`](#json) does: a body
  without `Content-Type: multipart/form-data` is a `415` error, and a body without a boundary or
  with a malformed part is a `400` error with the reason, such as
  `{"error":"invalid multipart body: the body ends before the last boundary"}`.
- `form.field(name)` and `form.file(name)` give the first field or file with that name. A text
  field is read as UTF-8, with invalid bytes replaced.
- `form.fields` is a `Vec<(String, String)>` and `form.files` a `Vec<UploadedFile>`, so a handler
  can take the bytes without a copy: `for file in form.files { store(file.file_name, file.bytes) }`.
- A file input without a chosen file sends a part with an empty file name and no bytes.
  `req.multipart()` leaves such a part out, so `form.file("photo")` is `None`.
- `file.content_type` is the type that the client sent, or `text/plain` if it sent none, so it
  does not prove what the file is.
- **The file name is not a safe path.** `file.file_name` is the client's text, cut to its last
  part as multer does: `../../etc/passwd` gives `passwd`, and `..` gives an empty name. It can
  still be empty, start with a dot, be hundreds of characters long, or be the name of a file that
  is already there. Store files under names of your own, such as an ID, and show the client's
  name only escaped with `html_escape`.
- [examples/uploads](../examples/uploads/src/lib.rs) is a page that uploads files, keeps them in
  memory and lists them, with a larger limit on its upload route only.

In tests, `.field(name, value)` and `.attach(name, file_name, bytes)` send a multipart body, like
`.field()` and `.attach()` in supertest. `.attach` takes the file's `Content-Type` from the
extension of its name:

```rust
let res = client
    .post("/photos")
    .field("title", "Holiday")
    .attach("photo", "beach.png", fs::read("tests/beach.png").unwrap())
    .send();
res.expect_status(200);
```

## Streams

rexpress reads the whole body of a request into `req.body` before any middleware runs, up to the
body limit. `server.handle_requests(prefix, handler)` changes that for the paths under `prefix`:
the handler gets the request as soon as its head has arrived, reads the body piece by piece as it
comes, and sends its answer as it writes it. Neither has a size limit, and the memory stays at a
few pieces however large the body is.

```rust
server.use_middleware("/upload", basic_auth(BasicAuth::new("Uploads").user("ann", "secret")));
server.handle_requests("/upload", |req, res, next| {
    if req.method != "PUT" {
        next.run(req, res);
        return Ok(());
    }
    let mut body = req.body_reader();
    body.set_idle_timeout(Duration::from_secs(30));
    let written = io::copy(&mut body, &mut File::create("upload.bin")?)?;
    res.status(201).text(format!("{written} bytes"));
    Ok(())
});
server.get("/upload", |_req, res| res.text("PUT a file here"));
```

| Express | rexpress |
|---|---|
| `req.pipe(fs.createWriteStream(path))` | `io::copy(&mut req.body_reader(), &mut File::create(path)?)?` |
| `res.write(chunk)`, then `res.end()` | `res.body_writer().write_all(chunk)?`; the answer ends when the handler returns |
| `next()`, and later `express.json()` reads the body | `next.run(req, res)` reads the body into `req.body`, then the middleware and routes after the handler run |
| `req.setTimeout(30000)` | `body.set_idle_timeout(Duration::from_secs(30))` |

- The handler is a middleware with access to the body that is not read yet. Middleware added
  before it run at the head too, with `req.body` still empty, so `basic_auth` answers `401`
  before a byte of the body is read.
  Middleware and routes added after it get the request from `next.run(req, res)`, with the body
  in `req.body` and the body limit as usual.
- `req.body_reader()` is a `Read`. A client that sent `Expect: 100-continue`, as curl does with a
  large file, gets `100 Continue` when the handler starts to read. A pause longer than
  `set_idle_timeout`, or than `set_request_timeout` if the handler set none, fails the read with
  `io::ErrorKind::TimedOut`.
- `res.body_writer()` is a `Write`. The first write sends the status and the headers that `res`
  has at that moment, and then each write goes out at once, as a chunk. With a `Content-Length`
  header the body goes out as it is and must have that length. A `HEAD` request gets the head
  only.
- The handler runs on a thread of its own, so it can wait for a file, another server or a slow
  client without holding up other connections. The reader and the writer can go to other
  threads, for example to read and write at once with `thread::scope`, but the answer ends when
  the handler returns.
- An error after the first write cuts the answer off: the last chunk is not sent and the
  connection closes, so the client sees that the answer is broken. A handler that answers before
  it has read the whole body gets its connection closed after the answer.
- Outside `handle_requests`, `req.body_reader()` reads `req.body`, and `res.body_writer()`
  collects the body in memory and sends it when the handler returns. The test client runs a
  `handle_requests` handler the same way, so its tests need no port.
- `req.json()` and `req.multipart()` under `handle_requests` are an error until `next.run` has
  read the body.
- [examples/stream-relay](../examples/stream-relay/src/lib.rs) passes a body of any size on to a
  TCP service and streams the service's answer back while the body is still coming.

## HTTP client

`rexpress::client` makes requests to other services, like `fetch` in Node.js. It speaks HTTP/1.1
over `std::net` and needs no other crates:

```rust
use std::time::Duration;
use rexpress::client::{self, HttpClient};

// A one-off request goes through a shared client with the default settings.
let res = client::get("http://127.0.0.1:7878/api/users").send()?;
println!("{} {}", res.status(), res.text());

// A JSON answer read into structs that derive `Deserialize`.
let todos: Vec<Todo> = client::get("http://127.0.0.1:7883/todos").send()?.json_as()?;

// A client of your own holds settings; its clones share its open connections.
let api = HttpClient::new().timeout(Duration::from_secs(5));
server.get("/weather", move |_req, res| {
    let forecast = api.get("http://127.0.0.1:9000/forecast?city=Kyiv").send()?;
    res.status(forecast.status()).json_text(forecast.text());
    Ok(())
});
```

| fetch | rexpress |
|---|---|
| `await fetch(url)` | `client::get(url).send()?` |
| `fetch(url, { method: "POST", body: "text" })` | `client::post(url).body("text").send()?` |
| `headers: { Accept: "text/html" }` | `.header("Accept", "text/html")` |
| `body: JSON.stringify(todo)` with `Content-Type: application/json` | `.json(&todo)`, or `.json_text(text)` |
| `body: new URLSearchParams({ q: "x" })` | `.form([("q", "x")])` |
| `headers: { Cookie: "SID=1" }` | `.cookie("SID", "1")` |
| `res.status`, `res.headers.get(name)` | `res.status()`, `res.header(name)`, `res.headers()` |
| `await res.text()`, `await res.json()` | `res.text()`, `res.json()?`, `res.json_as::<T>()?`, `res.body()` |
| `signal: AbortSignal.timeout(5000)` | `HttpClient::new().timeout(Duration::from_secs(5))` |
| `redirect: "manual"` | the default; `HttpClient::new().follow_redirects(5)` follows them |

`client::request("PROPFIND", url)` and `api.request("PROPFIND", url)` take any method.
`res.url()` is the URL of the answer, the last one after redirects, and `res.into_body()` takes
the body out without a copy.

### Errors of the client

`send()` returns `Result<ClientResponse, ClientError>`. An answer with any status, `404` and
`500` included, is a `ClientResponse`, as with `fetch`. A `ClientError` means that there is no
answer. With `?` in a handler it becomes a `500`, as any other error does. To answer in your own
way, take the `Result` apart with `match`, as a gateway does:

```rust
use std::time::Duration;
use rexpress::client::HttpClient;

let api = HttpClient::new().timeout(Duration::from_secs(5));
server.get("/users", move |_req, res| match api.get("http://127.0.0.1:7878/api/users").send() {
    Ok(answer) => res.status(answer.status()).json_text(answer.text()), // 200, 404, 500: as it came
    Err(err) if err.is_timeout() => res.status(504).text("Gateway Timeout"),
    Err(err) => {
        eprintln!("{err}"); // GET http://127.0.0.1:7878/api/users: cannot connect to ...
        res.status(502).text("Bad Gateway");
    }
});
```

`err.kind()` tells what happened, and the text of the error names the request and the reason:

| What happened | `err.kind()` | `err.to_string()` |
|---|---|---|
| Nothing listens on the port, or the host name is unknown | `ErrorKind::Connect` | `GET http://127.0.0.1:7878/api/users: cannot connect to 127.0.0.1:7878: Connection refused (os error 111)` |
| The server sent nothing for `read_timeout` | `ErrorKind::Timeout` | `GET http://127.0.0.1:7878/api/users: the server sent nothing for 30s` |
| The request took longer than `timeout` | `ErrorKind::Timeout` | `GET http://127.0.0.1:7878/api/users: the request took longer than its timeout of 5s` |
| The server closed the connection before it answered | `ErrorKind::Io` | `GET http://127.0.0.1:7878/api/users: the server closed the connection without an answer` |
| `https://`, a malformed URL, a header with a line break | `ErrorKind::InvalidRequest` | `GET https://example.com/: https:// is not supported yet: the client speaks http:// only` |
| The answer breaks off, or it is not HTTP | `ErrorKind::InvalidResponse` | `GET http://127.0.0.1:7878/api/users: the answer ends after 100 of the 945 bytes of its body` |
| The body is over `max_body_size` | `ErrorKind::TooLarge` | `GET http://127.0.0.1:7878/api/users: the body is over the limit of 16777216 bytes` |
| More redirects than `follow_redirects` allows: here `/api/users` and `/login` send to each other, and the error names the last URL | `ErrorKind::TooManyRedirects` | `GET http://127.0.0.1:7878/login: more than 5 redirects; the next one goes to /api/users` |
| `json()` or `json_as::<T>()` of the answer on a body that does not fit | `ErrorKind::Json` | ``GET http://127.0.0.1:7878/api/users: the body does not fit the type (missing field `title` at line 1 column 2); body: {}`` |

`err.is_timeout()` is `err.kind() == ErrorKind::Timeout`. `json()` and `json_as()` of the answer
return a `Result` too, so `?` and `match` work on them the same way.

### How the client works

- The client keeps a connection open after a request, and the next request to the same host and
  port goes on it. An idle connection is kept for a second less than the server's
  `Keep-Alive: timeout`, or 4 seconds. A `GET`, `HEAD`, `PUT`, `DELETE` or `OPTIONS` that finds
  its idle connection closed by the server goes again on a new one.
- The body comes as the server sends it: with `Accept-Encoding: gzip` in the request, a gzipped
  body stays gzipped. The client reads the whole body into memory.
- `res.cookie("SID")` reads a cookie that the answer sets. The client keeps no cookies between
  requests.
- `https://` is not supported yet: it is an error.
- The client blocks the thread until the answer comes. In a handler it blocks the worker, so the
  worker's other connections wait too.

| Setting | Default | Meaning |
|---|---|---|
| `timeout(duration)` | none | The whole request: connecting, sending, the answer with its body, redirects included |
| `connect_timeout(duration)` | 10 s | Waiting for a connection |
| `read_timeout(duration)` | 30 s | Waiting for the server while sending the request or reading the answer |
| `max_body_size(bytes)` | 16 MiB | The largest body of an answer |
| `follow_redirects(max)` | 0 | Follow up to `max` redirects; `303`, and `302` after a `POST`, go on as `GET` |

[examples/http-proxy](../examples/http-proxy/src/lib.rs) is a gateway built on the client. It passes
every request on to another server, answers with that server's answer, and prints the exchange:

```sh
cargo run -p basic                                # the server behind the proxy, port 7878
cargo run -p http-proxy -- http://127.0.0.1:7878  # the proxy, port 7882; --verbose adds headers and bodies
curl -i http://127.0.0.1:7882/api/status
```

```
[w11] GET /api/status -> 200 application/json, 65 B in 1.03 ms
[w10] POST /api/login, 5 B -> 200 application/json, 16 B in 1.60 ms
[w15] GET /api/status -> 502 in 0.38 ms: GET http://127.0.0.1:7878/api/status: cannot connect to 127.0.0.1:7878: Connection refused (os error 111)
```

## Static files

```rust
server.serve_static("/static", concat!(env!("CARGO_MANIFEST_DIR"), "/static"));
```

`serve_static(prefix, dir)` serves the files of `dir` under `prefix`, like
`app.use(prefix, express.static(dir))`. `set_static_directory(dir)` is short for
`serve_static("/static", dir)`.

- Files are served under `/static/...` with a `Content-Type` based on the extension,
  `ETag` / `304`, single-range `Range` requests and gzip. A directory URL serves its
  `index.html`.
- `GET` and `HEAD` get the file; other methods get `405` with `Allow: GET, HEAD, OPTIONS`.
- `..` segments get `400` (see [Routing](#routing)); file names starting with `.` and symbolic
  links that lead out of the directory get `404`.
- A middleware on a part of the static directory, such as `/static/private`, protects every
  file under it.
- An unknown path gets `404.html` from the first directory that has one.
- `serve_static` panics if the directory does not exist or is not a directory; the
  message shows the path, and for a missing directory also the current directory. A relative
  path is resolved from the current directory. `CARGO_MANIFEST_DIR` is handy during
  development, but it is the absolute source path on the build machine, so a deployed binary
  takes the path at runtime, for example from an argument or an environment variable.
- The prefix is fixed text: `serve_static("/users/:id", dir)` panics.

### Several directories

```rust
server.serve_static("/assets", "dist/assets");
server.serve_static("/", "public");
server.serve_static("/", "uploads");
```

- Directories are tried in the order of the calls, as in Express: `/logo.png` comes from
  `public`, or from `uploads` if `public` does not have it.
- A `GET` request goes to the first of these that answers it:
  1. a route without parameters, such as `/about`;
  2. a file;
  3. a route with parameters or a wildcard, such as `/users/:id` or `/*path`;
  4. the [fallback page](#single-page-apps);
  5. `404`.
- Under a prefix other than `/`, a path that is not a file gets `404`, and routes with
  parameters do not see it: `/assets/missing.js` gets `404` even with a route `/*path`. The
  prefix itself without the last `/`, `/assets`, goes to the routes.

### Caching

```rust
server.serve_static("/assets", "dist/assets").max_age(365 * 24 * 60 * 60);
```

- `.max_age(secs)` sends `Cache-Control: public, max-age=secs`, like the `maxAge` option of
  `express.static`: the browser keeps the file and does not ask for it until then.
- Without it the files have `Cache-Control: no-cache`: the browser asks every time and gets
  `304` with no body if the file has not changed.
- A year suits files whose names change with their contents, such as `index-3f2a1c.js` from
  Vite. For other files take minutes or hours.

### Single-page apps

```rust
server.get("/api/notes", list_notes);
server.serve_static("/assets", "dist/assets").max_age(365 * 24 * 60 * 60);
server.serve_static("/", "dist").fallback("index.html");
```

A single-page app draws its pages in the browser, at addresses such as `/notes/2`. On a reload
the browser asks the server for `/notes/2`, and `.fallback("index.html")` answers with
`index.html`, like `connect-history-api-fallback` in Express. The app then draws the page.

- The fallback answers a `GET` or `HEAD` request that no file and no route took, that asks for a
  page (its `Accept` has `text/html` or `*/*` and does not start with `application/json`), and
  whose last segment has no `.`: `/notes/2` gets `index.html`, and `/missing.js` gets `404`.
- The page refers to its files by absolute paths, such as `/assets/app.js`: at `/notes/2`, the
  relative `assets/app.js` would be `/notes/assets/app.js`.
- `fetch` sends `Accept: */*`, so a missing API path would get the page too. The example's
  `fetch` sends `Accept: application/json`.
- A fallback under a prefix answers only under it:
  `serve_static("/admin", "admin").fallback("index.html")` answers `/admin/users/7`, not
  `/users/7`.
- `fallback` panics if the file is not in the directory.

The [spa](../examples/spa/src/lib.rs) example is such an app: `cargo run -p spa`.

A handler sends a single file with `res.send_file`. Pages with values in them are
[templates](#templates).

## Templates

`res.render` sends a page made from a template and the values in it, like `res.render` in
Express. Templates are HTML files in the folder that `server.set_views` names. It reads and
parses them once, at startup, so a page reads no files; restart the server to see a changed
template.

```rust
use serde::Serialize;

#[derive(Serialize)]
struct Account {
    login: String,
    name: String,
}

server.set_views("views");
server.get("/account", |_req, res| {
    let account = Account { login: "alice".to_owned(), name: "Alice".to_owned() };
    res.render("account", &account)
});
```

`views/account.html`:

```html
<h1>Hello, {{name}}</h1>
<p>Your login is {{login}}.</p>
```

- `{{name}}` puts in a value, and `{{user.name}}` a value inside another one. Every value is
  escaped, as with `html_escape`, so `<script>` in a name shows as text, and the handler needs no
  care for it.
- Text and numbers show as they are, `true` and `false` as words, and `null` (a `None`) as
  nothing.
- A value that is missing, or that is a list or an object, is an error, and so is a view that is
  not there. The client gets `500`, and the log says which view and which value:
  `GET /account -> 500: view "account": no value for {{nmae}}`.
- `res.render("admin/users", &data)` takes `views/admin/users.html`.
- The data is a reference to anything that serde turns into JSON: `&user`, a map, or `&()` for a
  page without values. A `rexpress::json::Value` goes by value, `res.render("App", props)`, and
  reaches the engine as it is, without a copy. Without the `serde` feature, the data is such a
  `Value`.
- `res.render` returns `rexpress::Result`, so a handler ends with it or puts `?` after it.
  `res.status(401).render("login", &form)` sends the page with another status.
- A mistake in a template, such as `{{name` without `}}`, stops the server at startup with the
  file and the line.
- The built-in engine has no conditions, loops or partials. For those, plug in another
  engine.

| Express | rexpress |
|---|---|
| `app.set("views", "./views")` and `app.set("view engine", "hbs")` | `server.set_views("views")` |
| `res.render("account", user)` | `res.render("account", &user)?` |
| `{{name}}` in Handlebars, escaped | `{{name}}`, escaped |
| `{{{html}}}` in Handlebars, not escaped | none: such a template stops the server at startup |
| `app.engine("jsx", ...)` | `server.set_view_engine(engine)`, see below |

### Your own engine

An engine is a type with the `ViewEngine` trait. It gets the name of the view and the data, a
`json::Value` of its own, and returns the HTML that `res.render` sends. An app has one engine, and
`set_view_engine` takes the place of `set_views`. This one plugs in
[minijinja](https://docs.rs/minijinja), with its conditions and loops, after
`minijinja = { version = "2", features = ["loader"] }` in `Cargo.toml`:

```rust
use rexpress::{HttpError, ViewEngine, json::Value};

struct Jinja(minijinja::Environment<'static>);

impl ViewEngine for Jinja {
    fn render(&self, view: &str, data: Value) -> Result<String, HttpError> {
        Ok(self.0.get_template(&format!("{view}.html"))?.render(data)?)
    }
}

let mut env = minijinja::Environment::new();
env.set_loader(minijinja::path_loader("views"));
server.set_view_engine(Jinja(env));
```

An error that the engine returns goes to the client as is, such as `HttpError::not_found`. Other
errors, through `?`, are a `500`.

[examples/react-ssr](../examples/react-ssr/src/lib.rs) renders React the same way. Its engine runs
the React bundle in V8 and puts the HTML and the props into `index.html`, and the handler calls
`res.render("App", props)`. Each worker keeps its own V8, warmed up in `on_worker_start`. The
engine turns the props into JSON text and frees them before V8 runs, as the handler did before,
so a page costs the same as without the engine.

## Sessions

```rust
use rexpress::MemorySessionStore;

server.enable_sessions(MemorySessionStore::new(), 30 * 60);

server.post("/settings", |req, res| {
    req.session()?.set([("theme", "dark"), ("lang", "en")])?;
    res.text("Settings saved");
    Ok(())
});

server.get("/settings", |req, res| {
    let session = req.existing_session()?;
    let theme = session.as_ref().and_then(|s| s.get("theme")).unwrap_or("light");
    res.text(format!("Theme: {theme}"));
    Ok(())
});
```

- `req.session()` returns the session of the request and starts a new, unsaved one if there is
  none. `req.existing_session()` returns `None` instead. On first use they call the store's
  `load` if the request has a valid `SID` cookie, plus `touch` when the session needs
  extending or `remove` when it has expired. Handlers that do not ask for a session do not
  call the store.
- `session.get(key)` reads a value. `session.set` writes one pair, `session.set(("theme",
  "dark"))`, or several at once from an array of pairs, a `Vec`, a `HashMap` or a `BTreeMap`.
  Every call saves the whole session to the store right away with one write. If the write
  fails, `set` returns the error and the session keeps its previous values.
- `session.remove(key)` saves the session if the key existed.
- `session.regenerate_id()` saves the session under a new ID and then removes the old one;
  call it after login to prevent session fixation. If removing the old ID fails, it returns the
  error, but the session already has the new ID and the new cookie is sent.
- `session.destroy()` removes a stored session from the store and clears the cookie, for
  example on logout. Afterwards the handle holds a new empty session that is saved only if you
  write to it.
- `req.session()`, `req.existing_session()`, `set`, `remove`, `regenerate_id` and `destroy`
  return `Result<_, StoreError>`: every store error comes back to your handler, and the handler
  decides what to answer. Without `enable_sessions`, `req.session()` and
  `req.existing_session()` return an error.
- Session data is a map of strings and stays on the server. The session ID is 128 random bits
  from `getentropy`. rexpress sends it in the `SID` cookie (`Path=/`, `Max-Age=ttl_secs`,
  `HttpOnly`, `SameSite=Lax`) after a successful write or an extension, and clears the cookie
  after `destroy` of a stored session.
- A session lives `ttl_secs` after it was last written or extended. When a handler loads a
  session that is past half of that time, rexpress extends it with the store's `touch` and
  renews the cookie. An active user stays logged in; an idle session ends `ttl_secs / 2` to
  `ttl_secs` after the last request whose handler loaded it.
- Worker 0 calls the store's `cleanup_expired` once a minute on its event loop thread and logs
  the error if it fails.
- Each request works with its own copy of the session, and every write saves the whole copy.
  When two requests of one user write at the same time, the last write wins for the whole
  session, and it can re-create a session that the other request destroyed.
- `MemorySessionStore` keeps sessions in process memory behind its own mutex. It is shared by
  all workers and is cleared when the server restarts.

### Custom session store

To keep sessions somewhere else, for example in a database, implement `SessionStore`:

```rust
use rexpress::{Session, SessionStore, StoreError};

struct MyStore;

impl SessionStore for MyStore {
    fn load(&self, id: &str) -> Result<Option<Session>, StoreError> {
        todo!()
    }

    fn save(&self, session: &Session) -> Result<(), StoreError> {
        todo!()
    }

    fn touch(&self, session: &Session) -> Result<(), StoreError> {
        todo!()
    }

    fn remove(&self, id: &str) -> Result<(), StoreError> {
        todo!()
    }

    fn cleanup_expired(&self, now: u64) -> Result<(), StoreError> {
        todo!()
    }
}
```

- rexpress calls `load`, `save`, `touch` and `remove` inside `req.session()`,
  `req.existing_session()` and the session's `set`, `remove`, `regenerate_id` and `destroy`,
  and returns their errors to your handler. `cleanup_expired` runs once a minute on worker 0's
  event loop thread, so a slow cleanup delays the connections of worker 0.
- `StoreError` is `Box<dyn Error + Send + Sync>`, so driver errors convert with `?`.
- `touch` extends a loaded session that is past half of its lifetime, and
  `session.expires_at()` already holds the new expiry. It only has to save that, such as
  `UPDATE sessions SET expires_at = ...`. Without it, the default `touch` calls `save` and
  writes the whole session.
- Save `session.id()`, `session.data()` and `session.expires_at()` (Unix time in seconds).
  Rebuild a loaded session with `Session::from_parts(id, data, expires_at)`.
- [`examples/basic/src/json_session_store.rs`](../examples/basic/src/json_session_store.rs) is a
  complete store that keeps each session in its own JSON file.

### Locking

All workers call the store at the same time, and rexpress does not lock it: the store is
`Send + Sync` and chooses its own synchronization.

| Store | Synchronization |
|---|---|
| `MemorySessionStore` | Built-in `Mutex` around the session map |
| Store with one database connection | Your own `Mutex`, for example `client: Mutex<postgres::Client>` |
| Store with a connection pool or one connection per worker thread | No lock needed |
| `JsonFileSessionStore` from the `basic` example | No lock: every save writes a temporary file and renames it |

## Workers and shutdown

```rust
server.set_workers(HttpServer::available_cores());
server.on_worker_start(|worker| eprintln!("worker {worker} is ready"));
```

- By default the server runs one worker. Each worker is a thread with its own event loop and
  its own listening socket on the same port (`SO_REUSEPORT`), and the kernel spreads new
  connections between them. This works on Linux on x86, x86_64, aarch64, arm and riscv64.
  Elsewhere, macOS included, `set_workers` falls back to one worker and says so at startup:
  macOS has `SO_REUSEPORT`, but its kernel does not spread connections between the sockets.
- Handlers run on their worker's event loop, like callbacks in Node.js: long blocking work in a
  handler holds up the other connections of that worker. [Handler threads](#handler-threads)
  take handlers off the event loop.
- `on_worker_start` runs in every worker thread before that worker starts accepting; worker 0
  is the thread that called `handle_incoming_connections`. The port is already open, so
  connections that arrive meanwhile wait until the hook returns. This is the place to create
  `thread_local` resources; the `react-ssr` example warms up V8 there.
- On Ctrl+C or SIGTERM the workers stop accepting connections and finish the responses in
  progress, waiting no longer than the shutdown timeout. A second Ctrl+C or SIGTERM ends the
  process at once with exit code 130.

## Handler threads

In Express, `await db.query(sql)` waits for the database while the process serves other
requests. A rexpress handler is synchronous and by default runs on its worker's event loop, so a
handler that waits 5 ms for a database holds up every other connection of that worker for those
5 ms. `set_handler_threads` gives middleware and handlers threads of their own. From
[examples/handler-threads](../examples/handler-threads/src/lib.rs), whose stand-in database takes
5 ms a query:

```rust
// main.rs: up to 128 handlers wait at once
server.set_handler_threads(128);

// lib.rs: `db` is a pool of database connections, as `r2d2::Pool` is
server.get("/users/:id", move |req, res| {
    let id: u32 = req.params["id"].parse().map_err(|_| HttpError::not_found("no such user"))?;
    // Waits for a free connection and for the query. Only this handler's thread waits.
    let user = db.get()?.find_user(id)?.ok_or_else(|| HttpError::not_found("no such user"))?;
    res.json(&user);
    Ok(())
});
```

The worker reads the request and gives it to a free handler thread. The thread runs the
middleware and the handler, and the worker sends the response. A blocking database driver with a
connection pool, such as `postgres` with `r2d2`, works in a handler as it is, and so does the
[HTTP client](#http-client).

```
worker:     reads A → gives A to a thread → reads B → gives B to a thread → sends the answer to A
handler-3:  [A: waits 5 ms for the database ... res.json]
handler-7:                    [B: waits for the database ...]
```

A handler's code reads straight down, as with `await` in Express, but its calls still block: a
waiting handler holds its thread until the database answers. That thread is a handler thread, so
the worker goes on. Unlike `await`, which holds no thread, each waiting request holds one, so at
most as many requests wait at once as there are threads. A waiting thread uses no CPU and about
10 KB of memory: the 128 threads of the example add 1.2 MB.

Give as many threads as requests that may wait at the same time. When every thread waits, the
next request waits in a queue for a free thread, a fast request too. Threads above the number of
database connections do not make queries faster, but they keep the requests that need no
database fast while the others wait for a connection.

Measured on the example with 8 workers on 8 cores, a database of 32 connections, and 100
connections with keep-alive. `/users/1` runs one 5 ms query, and `/health` needs no database:

| Load | On the event loops | 64 handler threads | 128 handler threads |
|---|---|---|---|
| `/users/1` | 1,536 req/s | 6,307 req/s | 6,302 req/s |
| `/health` at 1,000 req/s over 10 more connections, while the 100 load `/users/1` | p50 63 ms, p99 85 ms | p50 6.8 ms, p99 9.1 ms | p50 0.13 ms, p99 0.50 ms |
| `/health` alone | 969,398 req/s | 464,939 req/s | 456,683 req/s |

- On the event loops each of the 8 workers runs one handler at a time: 8 × 200 queries of 5 ms
  a second, and `/health` waits behind them.
- With handler threads the 32 database connections are the limit: 32 × 200 queries a second.
  The other requests to `/users/1` wait for a connection in `db.get()`.
- 64 threads are all taken by the 100 connections to `/users/1`, so `/health` waits in the queue
  for a free thread. With 128 threads some are always free.
- Passing a request to a thread and the response back costs about 9 µs of CPU. That halves the
  requests per second of a handler that answers at once, and is nothing next to a database
  query. An app whose handlers do not wait does not need handler threads.

With handler threads:

- `req.worker()` is still the index of the worker that took the connection.
- A connection has one request at a handler at a time, so pipelined requests get their answers
  in order.
- A handler has no time limit: the [timeouts](#timeouts-and-limits) cover reading the request
  and sending the answer. When the client leaves, the handler runs to its end and its answer is
  dropped.
- Requests that wait for a thread are at most one per connection, so `set_max_connections`
  limits the queue too.
- Graceful shutdown waits for the handlers that are running, up to the shutdown timeout.
- WebSocket handlers stay on the event loop. The handshake goes through the middleware on a
  handler thread, and the socket keeps the `req.locals` they put in.
- `on_worker_start` does not run on handler threads: make a `thread_local` resource on its first
  use in each thread, or share one resource through an `Arc`.
- The iterator that `res.stream` gets must be `Send`, because a handler thread makes the body and
  the worker sends it. This holds without handler threads too.
- The [test client](#testing-your-app) runs handlers on the test's thread, with handler threads
  or without.

```sh
./scripts/bench.sh -a handler-threads -p 100 -k 0        # /users/1 on 128 handler threads
./scripts/bench.sh -a handler-threads -t 0 -p 100 -k 0   # the same on the event loops
```

## Timeouts and limits

| Setter | Default | Meaning |
|---|---|---|
| `set_keep_alive_timeout(secs)` | 5 | Time to wait for the first byte of a request after a connection is accepted or a response is sent; then the connection is closed |
| `set_header_timeout(secs)` | 10 | Time to receive the request line and headers, counted from the first byte; then `408` |
| `set_request_timeout(secs)` | 30 | Time to receive the whole request including the body, counted from the first byte; then `408`. Under [`handle_requests`](#streams), the longest pause in a body that the handler reads |
| `set_write_timeout(secs)` | 30 | Time the client may stall while reading a response; then the connection is closed |
| `set_max_connections(n)` | 1000 | Connections above the limit, counted over all workers, get `503` at once |
| `set_max_body_size(bytes)` | 1 MiB | The largest request body; a larger one gets `413`. A body read with `req.body_reader()` under [`handle_requests`](#streams) has no limit |
| `set_shutdown_timeout(secs)` | 10 | How long a graceful shutdown waits for responses in progress, handlers on handler threads included |

The request line and headers are limited to 8 KiB (`431`), and the body to `set_max_body_size`,
or to the `max_body_size` of its [route](#uploads-and-the-body-limit), with `Content-Length` or
chunked encoding (`413`). Raw input buffered for one connection is limited to twice the body
limit of the request being read, and at least 128 KiB: 2 MiB by default. When the buffer is
full, the server stops reading from the connection until it has handled the requests in it; a
request that does not fit, such as a chunked body in tiny chunks, closes the connection.

## Behind a proxy

`req.ip()` is the address of the connection. With nginx or a load balancer in front of the
server, that is the proxy's address, and the proxy sends the client's address in
`X-Forwarded-For`. Tell the server which proxies to believe, like `app.set("trust proxy", ...)`
in Express:

```rust
server.set_trusted_proxies(["127.0.0.1", "10.0.0.0/8"]);

server.get("/whoami", |req, res| {
    res.text(format!("{} {} {}", req.ip(), req.protocol(), req.hostname().unwrap_or("-")));
});
```

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
}
```

- For a request from a trusted proxy, `req.ip()` reads `X-Forwarded-For` from the right and skips
  the trusted proxies in it, as Express does: `6.6.6.6, 203.0.113.7` from nginx on `127.0.0.1`
  gives `203.0.113.7`. The addresses to the left of the first untrusted one were written by the
  client and are not used.
- `req.protocol()` gives `X-Forwarded-Proto`, `https` when the proxy takes HTTPS, and
  `req.hostname()` gives `X-Forwarded-Host` when the proxy sends one.
- For other requests, and without `set_trusted_proxies`, the `X-Forwarded-*` headers are ignored,
  because any client can send them.
- An entry is an IPv4 or IPv6 address or network; anything else panics at startup.
- The `basic` example reads the list from `TRUSTED_PROXIES`, as an app takes it from its
  configuration: `TRUSTED_PROXIES=127.0.0.1 cargo run -p basic`. `/api/me` then gives the
  client's address at login as `login_ip`.
- An IPv4 client of a server that listens on IPv6, `[::]:8080`, has its IPv4 address: `1.2.3.4`,
  not `::ffff:1.2.3.4` as in Node.js.

## Testing your app

`rexpress::testing` sends requests into your app in-process, like
[supertest](https://www.npmjs.com/package/supertest) for Express. It opens no port and starts no
thread, so tests run in parallel and each request takes microseconds. A request goes through the
same parser, middleware, routes, sessions, static files and gzip as a request from the network.

Build the app in a function in `src/lib.rs`, the way an Express app is exported from `app.js`.
`src/main.rs` then starts it, and tests in `tests/` pass it to the client:

```rust
// src/lib.rs
pub fn app(store: impl SessionStore + 'static) -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7878");
    server.enable_sessions(store, 30 * 60);
    server.post("/api/login", login);
    server.get("/api/me", me);
    server
}

// src/main.rs
fn main() {
    let mut server = my_app::app(JsonFileSessionStore::new("sessions").unwrap());
    server.set_workers(HttpServer::available_cores());
    server.handle_incoming_connections();
}

// tests/api.rs
use rexpress::{MemorySessionStore, testing::TestClient};

#[test]
fn login_me_logout() {
    let client = TestClient::new(my_app::app(MemorySessionStore::new()));
    let browser = client.agent(); // keeps cookies between requests, like one browser

    browser.post("/api/login").body("alice").send().expect_status(200);

    let me = browser.get("/api/me").send();
    me.expect_status(200).expect_header("content-type", "application/json");
    assert_eq!(me.json().get("user").and_then(|v| v.as_str()), Some("alice"));

    browser.post("/api/logout").send().expect_status(200);
    browser.get("/api/me").send().expect_status(401);
}
```

| supertest | rexpress |
|---|---|
| `request(app)` | `TestClient::new(app())` |
| `request.agent(app)` | `client.agent()`: keeps cookies between requests; two agents are two browsers |
| `.get(path)`, `.post(path)`, `.put`, `.patch`, `.delete`, `.head`, `.options` | The same names; `.request("PROPFIND", path)` for other methods |
| `.set("Accept", "text/html")` | `.header("Accept", "text/html")` |
| `.set("Cookie", "theme=dark")` | `.cookie("theme", "dark")` |
| `.send({ name: "alice" })` | `.json(&NewUser { name: "alice".into() })`, or `.json_text(r#"{"name":"alice"}"#)` |
| `.type("form").send({ name: "alice" })` | `.form([("name", "alice")])` |
| `.send("raw text")` | `.body("raw text")` |
| `.field(name, value)`, `.attach(name, file, file_name)` | `.field(name, value)`, `.attach(name, file_name, bytes)` |
| `.auth("ann", "secret")` | `.header("Authorization", "Basic YW5uOnNlY3JldA==")`; `.digest_auth("ann", "secret")` answers the `401` of [`digest_auth`](#digest-authentication) as a browser does |
| `.expect(200)` | `.send().expect_status(200)` |
| `.expect("Content-Type", "application/json")` | `.expect_header("content-type", "application/json")` |
| `res.status`, `res.headers`, `res.text`, `res.body` | `res.status()`, `res.header(name)`, `res.headers()`, `res.text()`, `res.json()`, `res.json_as::<Todo>()`, `res.body()` |

- In supertest `.send(body)` sets the body. Here `.send()` sends the request.
- A failed `expect_status` or `expect_header` shows the request, the status and the start of the
  body, and points at the line of the test:

  ```
  GET /api/me: expected status 200, got 401
  body: {"error":"not logged in"}
  ```

- `res.json_as::<Todo>()` reads the body into a struct. A body that does not fit fails the test
  with serde's reason and the start of the body:

  ```
  GET /todos/1: the body does not fit the type (missing field `done` at line 1 column 20)
  body: {"id":1,"title":"x"}
  ```

- `res.cookie("SID")` reads a cookie that the response sets, and `agent.cookie("SID")` a cookie
  that the agent keeps. `Max-Age=0` or a past `Expires` removes a kept cookie.
- The client sends no `Accept-Encoding`, so bodies come uncompressed. A test of gzip sets the
  header itself.
- `HEAD` answers and `1xx`, `204` and `304` answers have no body, as on the network. The transport
  headers `Date`, `Server`, `Connection`, `Content-Length` and `Transfer-Encoding` are not there.
- `on_worker_start` runs once, as worker 0, when the client is created.
- `set_handler_threads` changes nothing here: the client runs handlers on the test's thread.
- Requests come from `127.0.0.1`, and that is what `req.ip()` gives.
- Not covered: a WebSocket conversation (only the answer to the handshake), timeouts and
  keep-alive.
- `server.sockets()` sends nothing here: `send` and `close` return `false`.

The tests of the examples:

- [examples/basic/tests/api.rs](../examples/basic/tests/api.rs): the JSON API, pages, static files,
  gzip, login and logout with the `user` cookie and the address at login.
- [examples/auth-middleware/tests/login.rs](../examples/auth-middleware/tests/login.rs): the
  middleware that sends visitors to the login form, login through the form, the `next` parameter
  that never leads to another site, the name change over JSON, escaping and logout.
- [examples/websocket-chat/tests/chat.rs](../examples/websocket-chat/tests/chat.rs): the page, the
  WebSocket handshake with a name, and `400` without a name or with a long one.
- [examples/todo-api/tests/todos.rs](../examples/todo-api/tests/todos.rs): every status of a JSON API,
  with structs sent by `.json(&value)` and read by `json_as::<T>()`.
- [examples/http-proxy/tests/proxy.rs](../examples/http-proxy/tests/proxy.rs): requests through the
  proxy to a fake upstream on a `TcpListener`, which records what reaches it.
- [examples/handler-threads/tests/api.rs](../examples/handler-threads/tests/api.rs): the API on the
  stand-in database, and a query that waits for a free connection.
- [examples/spa/tests/spa.rs](../examples/spa/tests/spa.rs): `index.html` at every address of the
  app, files with `max-age`, and the API that answers with JSON, not with the page.
- [examples/uploads/tests/uploads.rs](../examples/uploads/tests/uploads.rs): uploads sent with
  `.field()` and `.attach()`, the list and the downloads, and the larger limit of the upload
  route.
- [examples/webdav/tests/webdav.rs](../examples/webdav/tests/webdav.rs): every WebDAV method on a
  folder in the temp directory, signed with `.digest_auth()`, the answers of `PROPFIND` in XML,
  the locks, and a file over the body limit that goes in through `PUT`.
- [examples/react-ssr/tests/ssr.rs](../examples/react-ssr/tests/ssr.rs): the page that React renders
  in V8, and the visit counter. On recent Intel and AMD CPUs, V8 runs only in the thread that set
  it up and in threads started from it afterwards. The test harness starts its threads earlier,
  so the tests set V8 up with `init_v8_for_tests`, which turns this guard off.

[rexpress/tests/testing.rs](../rexpress/tests/testing.rs) shows the rest of the client: forms,
cookies, `HEAD`, the request limits, `Range`, streams and failure messages.
[rexpress/tests/client.rs](../rexpress/tests/client.rs) tests the HTTP client against a rexpress
server on a real port and against fake servers.
[rexpress/tests/handler_threads.rs](../rexpress/tests/handler_threads.rs) and
[rexpress/tests/shutdown.rs](../rexpress/tests/shutdown.rs) test handler threads and graceful
shutdown on a real port. [rexpress/tests/cookies.rs](../rexpress/tests/cookies.rs) tests
`res.cookie` and `req.cookie`, and [rexpress/tests/client_address.rs](../rexpress/tests/client_address.rs)
tests `req.ip()` with and without trusted proxies. [rexpress/tests/routers.rs](../rexpress/tests/routers.rs)
tests routers, `mount` and the middleware of one route, and
[rexpress/tests/static_files.rs](../rexpress/tests/static_files.rs) tests `serve_static`: several
directories, their order with routes, `max_age` and the fallback page.
[rexpress/tests/uploads.rs](../rexpress/tests/uploads.rs) tests `req.multipart()` and the body
limits, also on a real port.
[rexpress/tests/bundled_middleware.rs](../rexpress/tests/bundled_middleware.rs) tests the
bundled middleware, and [rexpress/tests/templates.rs](../rexpress/tests/templates.rs) tests
`res.render` with the built-in engine and with an engine of the app's own.

## Project layout

```
rexpress/                  the server library
docs/                      this documentation
examples/basic/            pages, JSON API, sessions in JSON files
examples/react-ssr/        React SSR in V8, sessions in memory
examples/auth-middleware/  middleware with a login form, sessions in memory
examples/websocket-chat/   chat over WebSocket with a browser page
examples/todo-api/         JSON API with structs through serde, its routes in a router
examples/http-proxy/       HTTP gate in front of another server, with the HTTP client
examples/handler-threads/  handlers that wait on a slow database, on handler threads
examples/spa/              single-page app with routes in the browser, cached files, JSON API
examples/uploads/          a form that uploads files, kept in memory
examples/webdav/           a folder as a network drive over WebDAV, behind Digest authentication
examples/stream-relay/     a body of any size passed on to a TCP service and back, as streams
```

In each example `src/lib.rs` builds the app, `src/main.rs` starts it, and `tests/` tests it.

## Tests

```sh
cargo test --workspace
```

Each example has its own tests of the app over HTTP, for example `cargo test -p basic`. The
`react-ssr` tests need the frontend built (see [Examples](#examples)); without it they pass with a
note.

## Benchmark

`scripts/bench.sh` builds the `basic` example in release mode, starts it, loads `/api/status`
with [oha](https://github.com/hatoo/oha) and prints a summary table. It needs `oha`
(`cargo install oha`) and `taskset`. Run it with no options to see all of them.

```sh
./scripts/bench.sh -s 0-7 -c 8-13 -n 1000000
```

- `-s 0-7`: the server runs on CPUs 0 to 7, one worker per CPU.
- `-c 8-13`: oha runs on CPUs 8 to 13, so it does not take CPU time from the server.
- `-n 1000000`: one million requests in each run.
- `-a handler-threads` loads the example of [Handler threads](#handler-threads) instead, and
  `-t N` gives it `N` handler threads.

My Intel Core Ultra 7 265T, a 35 W processor, handles this, with the server on its 8 performance
cores and oha on 6 of its efficient cores:

```
==> summary (server CPUs: 0-7, oha CPUs: 8-13, 1000000 requests per run, no rate limit)
mode            conns        req/s      total time      average          p99      slowest   success
keep-alive        100       930104    1075.1487 ms    0.1049 ms    3.5314 ms   24.5378 ms   100.00%
keep-alive        250      1023552     976.9899 ms    0.2411 ms    6.4776 ms   49.5979 ms   100.00%
keep-alive        500      1055161     947.7229 ms    0.4527 ms    7.0960 ms   25.2966 ms   100.00%
no keep-alive     100       181715    5503.1091 ms    0.5452 ms    7.9388 ms   34.3615 ms   100.00%
```

`average`, `p99` and `slowest` are response times. With keep-alive, connections are reused and the
server answers about a million requests per second. The last run opens a new connection for every
request, so each request also pays for a TCP handshake.

### Compared with Express

I compared the `basic` example with the same app written in Express: the same pages, JSON API,
sessions in files, static files, template and timeouts, and one worker per core. The two servers
ran one after the other on the machine above, and oha sent each of them one million
`GET /api/status` requests over 100 keep-alive connections.

| Server | Cores | Requests per second | Time for 1,000,000 requests | Failed | Memory at start | Peak memory |
|---|---|---|---|---|---|---|
| rexpress, 1 worker | 1 | 285,769 | 3.50 s | 0 | 3.0 MiB | 3.2 MiB |
| Express, 1 process | 1 | 128,458 | 7.78 s | 0 | 79 MiB | 103 MiB |
| rexpress, 8 workers | 8 | 1,570,528 | 0.64 s | 0 | 3.1 MiB | 3.5 MiB |
| Express, `cluster` with 8 workers | 8 | 712,372 | 1.40 s | 0 | 280 MiB | 403 MiB |

rexpress answers 2.2 times as many requests as Express, on one core and on eight. Express takes
about 30 times as much memory in one process and more than 100 times as much with `cluster`.
None of the 12 million requests failed: every answer was `200 OK`.

- Versions: rexpress 0.6.5 built in release mode; Express 5.3.0 with express-session 1.19.0 and
  session-file-store 1.5.0 on Node.js 26.15.0 LTS with `NODE_ENV=production`; oha 1.17.0;
  Linux 7.3.
- The server ran on one performance core, CPU 0, or on all 8, CPUs 0-7. oha ran on the 12
  efficient cores, CPUs 8-19: on 6 of them, as in the run above, oha itself is the limit at about
  a million requests per second, and the 8 cores of rexpress stay half idle.
- Each run started the server, warmed it up with 3 seconds of the same load and then sent the
  million requests. The table gives the median of three rounds; the processor cooled down before
  every run.
- Memory is the resident memory (RSS) of the server process. Express with `cluster` runs 9
  processes that share part of their memory, so its row adds up their PSS, where a page shared by
  several processes counts once. Their RSS add up to 695 MiB at start and 826 MiB at the peak.
- The Express app turns off `ETag` and `X-Powered-By`, so both servers do the same work for
  `/api/status` and send about the same headers. Sessions run only on the routes that use them,
  as in rexpress, where a handler loads its session when it asks for one. The app is not in this
  repository; its status route and the start of the cluster are:

```js
const app = express();
app.disable("x-powered-by");
app.set("etag", false);
app.get("/api/status", (req, res) => {
  res.json({ status: "ok", server: "express", version: VERSION, worker: WORKER });
});

const WORKERS = os.availableParallelism();
if (WORKERS > 1 && cluster.isPrimary) {
  for (let i = 0; i < WORKERS; i++) cluster.fork();
} else {
  app.listen(7879, "127.0.0.1");
}
```

## License

rexpress is licensed under either of the [MIT license](../LICENSE-MIT) or the
[Apache License 2.0](../LICENSE-APACHE), at your option.

Unless you say otherwise, a contribution you send for inclusion in rexpress, as defined in the
Apache-2.0 license, is licensed the same way, without any additional terms or conditions.
