use std::collections::HashMap;

use super::{Handler, allow_header};
use crate::{http::Params, middleware::Middleware};

pub(super) struct Endpoint {
    pub(super) middleware: Vec<Middleware>,
    pub(super) handler: Handler,
    pub(super) max_body_size: Option<usize>,
}

#[derive(Default)]
struct Methods {
    one: HashMap<String, Endpoint>,
    any: Option<Endpoint>,
}

impl Methods {
    fn find(&self, method: &str) -> Option<&Endpoint> {
        self.one
            .get(method)
            .or_else(|| if method == "HEAD" { self.one.get("GET") } else { None })
            .or(self.any.as_ref())
    }

    fn add(&mut self, method: Option<&str>, endpoint: Endpoint) {
        match method {
            Some(method) => {
                self.one.insert(method.to_owned(), endpoint);
            }
            None => self.any = Some(endpoint),
        }
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        self.one.keys().map(String::as_str)
    }
}

#[derive(Default)]
struct Node {
    route: Option<Methods>,
    fixed: HashMap<String, Node>,
    params: Vec<(String, Node)>,
    wildcards: Vec<(String, Methods)>,
}

impl Node {
    fn insert(&mut self, segments: &[Segment<'_>]) -> &mut Methods {
        match segments {
            [] => self.route.get_or_insert_with(Methods::default),
            [Segment::Fixed(text), rest @ ..] => self.fixed.entry((*text).to_owned()).or_default().insert(rest),
            [Segment::Param(name), rest @ ..] => entry(&mut self.params, name).insert(rest),
            [Segment::Wildcard(name), ..] => entry(&mut self.wildcards, name),
        }
    }

    fn walk<'n, 'p>(
        &'n self,
        path: &'p str,
        values: &mut Vec<(&'n str, &'p str)>,
        visit: &mut impl FnMut(&'n Methods, &[(&'n str, &'p str)]) -> bool,
    ) -> bool {
        if path.is_empty() {
            return self.route.as_ref().is_some_and(|methods| visit(methods, values));
        }
        let (segment, rest) = path.split_once('/').unwrap_or((path, ""));
        if let Some(child) = self.fixed.get(segment)
            && child.walk(rest, values, visit)
        {
            return true;
        }
        for (name, child) in &self.params {
            values.push((name, segment));
            let done = child.walk(rest, values, visit);
            values.pop();
            if done {
                return true;
            }
        }
        for (name, methods) in &self.wildcards {
            values.push((name, path));
            let done = visit(methods, values);
            values.pop();
            if done {
                return true;
            }
        }
        false
    }

    fn each<'n>(&'n self, f: &mut dyn FnMut(&'n Methods)) {
        self.route.iter().chain(self.wildcards.iter().map(|(_, methods)| methods)).for_each(&mut *f);
        for child in self.fixed.values().chain(self.params.iter().map(|(_, child)| child)) {
            child.each(f);
        }
    }
}

fn entry<'a, T: Default>(items: &'a mut Vec<(String, T)>, name: &str) -> &'a mut T {
    let i = match items.iter().position(|(n, _)| n == name) {
        Some(i) => i,
        None => {
            items.push((name.to_owned(), T::default()));
            items.len() - 1
        }
    };
    &mut items[i].1
}

pub(super) enum Lookup<'a> {
    Found(&'a Endpoint, Params),
    WrongMethod(String),
    Missing,
}

#[derive(Default)]
pub(super) struct Routes {
    exact: HashMap<String, Methods>,
    tree: Node,
}

impl Routes {
    pub(super) fn add(&mut self, pattern: &str, method: Option<&str>, endpoint: Endpoint) {
        let segments = checked(pattern);
        let fixed: Option<Vec<&str>> = segments
            .iter()
            .map(|segment| if let Segment::Fixed(text) = segment { Some(*text) } else { None })
            .collect();
        let methods = match fixed {
            Some(fixed) => self.exact.entry(format!("/{}", fixed.join("/"))).or_default(),
            None => self.tree.insert(&segments),
        };
        methods.add(method, endpoint);
    }

    pub(super) fn find(&self, path: &str, method: &str, patterns: bool) -> Lookup<'_> {
        let Some(rest) = path.strip_prefix('/') else {
            return Lookup::Missing;
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);

        let mut allow = Vec::new();
        let mut matched = false;
        if let Some(methods) = self.exact.get(&path[..=rest.len()]) {
            if let Some(endpoint) = methods.find(method) {
                return Lookup::Found(endpoint, Params::default());
            }
            matched = true;
            allow.extend(methods.names());
        }

        if patterns {
            let mut found = None;
            self.tree.walk(rest, &mut Vec::new(), &mut |methods, values| match methods.find(method) {
                Some(endpoint) => {
                    let values = values.iter().map(|&(name, value)| (name.to_owned(), value.to_owned()));
                    found = Some((endpoint, Params::new(values.collect())));
                    true
                }
                None => {
                    matched = true;
                    allow.extend(methods.names());
                    false
                }
            });
            if let Some((endpoint, params)) = found {
                return Lookup::Found(endpoint, params);
            }
        }

        if matched { Lookup::WrongMethod(allow_header(allow.into_iter())) } else { Lookup::Missing }
    }

    pub(super) fn method_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.exact.values().flat_map(Methods::names).collect();
        self.tree.each(&mut |methods| names.extend(methods.names()));
        names
    }
}

pub(super) fn check(pattern: &str) {
    checked(pattern);
}

pub(super) fn check_prefix(prefix: &str) -> bool {
    let segments = parse(prefix).unwrap_or_else(|error| panic!("mount: invalid prefix {prefix:?}: {error}"));
    if let Some(Segment::Wildcard(name)) = segments.last() {
        panic!("mount: the prefix {prefix:?} ends with the wildcard \"*{name}\", so no path can go after it");
    }
    segments.iter().any(|segment| matches!(segment, Segment::Param(_)))
}

fn checked(pattern: &str) -> Vec<Segment<'_>> {
    parse(pattern).unwrap_or_else(|error| panic!("invalid route {pattern:?}: {error}"))
}

#[derive(Debug, PartialEq)]
enum Segment<'a> {
    Fixed(&'a str),
    Param(&'a str),
    Wildcard(&'a str),
}

fn parse(pattern: &str) -> Result<Vec<Segment<'_>>, String> {
    if !pattern.starts_with('/') {
        let hint = if pattern == "*" { r#"; "/*path" matches every path"# } else { "" };
        return Err(format!("a route starts with '/'{hint}"));
    }
    let mut segments = Vec::new();
    for text in pattern.split('/').filter(|text| !text.is_empty()) {
        if let Some(Segment::Wildcard(name)) = segments.last() {
            return Err(format!("the wildcard \"*{name}\" takes the rest of the path, so it must be the last segment"));
        }
        let segment = if let Some(name) = text.strip_prefix(':') {
            check_name("parameter", text, name, ":id")?;
            Segment::Param(name)
        } else if let Some(name) = text.strip_prefix('*') {
            check_name("wildcard", text, name, "*path")?;
            Segment::Wildcard(name)
        } else {
            Segment::Fixed(text)
        };
        if let Segment::Param(name) | Segment::Wildcard(name) = segment
            && segments.iter().any(|s| matches!(s, Segment::Param(n) | Segment::Wildcard(n) if *n == name))
        {
            return Err(format!("the name {name:?} is used twice"));
        }
        segments.push(segment);
    }
    Ok(segments)
}

fn check_name(kind: &str, text: &str, name: &str, example: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("the {kind} {text:?} needs a name, as in {example:?}"));
    }
    let starts_with_digit = name.starts_with(|c: char| c.is_ascii_digit());
    if starts_with_digit || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(format!(
            "{text:?} is not a {kind}: a {kind} takes a whole segment, and its name has only letters, digits \
             and '_' and does not start with a digit"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Body, Parse, RequestParser, Response};

    fn table(routes: &[(&str, &'static str)]) -> Routes {
        let mut table = Routes::default();
        for &(method, pattern) in routes {
            let handler: Handler = Box::new(move |_req, res| {
                res.text(pattern);
                Ok(())
            });
            let endpoint = Endpoint { middleware: Vec::new(), handler, max_body_size: None };
            table.add(pattern, (method != "ALL").then_some(method), endpoint);
        }
        table
    }

    fn found(table: &Routes, method: &str, path: &str) -> Option<String> {
        let Lookup::Found(endpoint, params) = table.find(path, method, true) else {
            return None;
        };
        let Parse::Complete(mut req, _) = RequestParser::default().advance(b"GET / HTTP/1.1\r\nHost: h\r\n\r\n", 1024)
        else {
            unreachable!()
        };
        let mut res = Response::new();
        (endpoint.handler)(&mut req, &mut res).unwrap();
        let Body::Bytes(pattern) = res.body else { unreachable!() };
        let mut text = String::from_utf8(pattern).unwrap();
        for (name, value) in params.iter() {
            text += &format!(" {name}={value}");
        }
        Some(text)
    }

    fn get(table: &Routes, path: &str) -> Option<String> {
        found(table, "GET", path)
    }

    fn allow(table: &Routes, method: &str, path: &str) -> String {
        match table.find(path, method, true) {
            Lookup::WrongMethod(allow) => allow,
            Lookup::Found(..) => panic!("{method} {path} found a handler"),
            Lookup::Missing => panic!("{method} {path} matched no route"),
        }
    }

    #[test]
    fn patterns_are_split_into_segments() {
        use Segment::*;
        for (pattern, expected) in [
            ("/", vec![]),
            ("//users///", vec![Fixed("users")]),
            ("/users/:id/posts", vec![Fixed("users"), Param("id"), Fixed("posts")]),
            ("/files/*path", vec![Fixed("files"), Wildcard("path")]),
            ("/v1/x:run/a*b", vec![Fixed("v1"), Fixed("x:run"), Fixed("a*b")]),
            ("/:user_2/*Rest1", vec![Param("user_2"), Wildcard("Rest1")]),
        ] {
            assert_eq!(parse(pattern), Ok(expected), "{pattern}");
        }
    }

    #[test]
    fn malformed_patterns_are_explained() {
        for (pattern, error) in [
            ("users", "a route starts with '/'"),
            ("*", r#"a route starts with '/'; "/*path" matches every path"#),
            ("/users/:", r#"the parameter ":" needs a name, as in ":id""#),
            ("/files/*", r#"the wildcard "*" needs a name, as in "*path""#),
            (
                "/users/:id?",
                r#"":id?" is not a parameter: a parameter takes a whole segment, and its name has only letters, digits and '_' and does not start with a digit"#,
            ),
            ("/user/:1:2", r#"":1:2" is not a parameter"#),
            ("/user/:1", r#"":1" is not a parameter"#),
            ("/files/*2", r#""*2" is not a wildcard"#),
            ("/:file.:ext", r#"":file.:ext" is not a parameter"#),
            ("/files/*path/edit", r#"the wildcard "*path" takes the rest of the path, so it must be the last segment"#),
            ("/:id/x/:id", r#"the name "id" is used twice"#),
            ("/:path/*path", r#"the name "path" is used twice"#),
        ] {
            let message = parse(pattern).unwrap_err();
            assert!(message.starts_with(error), "{pattern}: {message}");
        }
    }

    #[test]
    fn a_route_matches_with_and_without_a_trailing_slash() {
        let table = table(&[("GET", "/"), ("GET", "/users/"), ("GET", "/users/:id")]);
        assert_eq!(get(&table, "/").as_deref(), Some("/"));
        assert_eq!(get(&table, "/users").as_deref(), Some("/users/"));
        assert_eq!(get(&table, "/users/").as_deref(), Some("/users/"));
        assert_eq!(get(&table, "/users/7/").as_deref(), Some("/users/:id id=7"));
        assert_eq!(get(&table, "*"), None);
    }

    #[test]
    fn fixed_text_beats_a_parameter_and_a_parameter_beats_a_wildcard() {
        let table = table(&[
            ("GET", "/files/*path"),
            ("GET", "/files/:name"),
            ("GET", "/files/readme"),
            ("GET", "/files/:dir/:name"),
            ("GET", "/:a/:b/c"),
        ]);
        assert_eq!(get(&table, "/files/readme").as_deref(), Some("/files/readme"));
        assert_eq!(get(&table, "/files/a").as_deref(), Some("/files/:name name=a"));
        assert_eq!(get(&table, "/files/a/b").as_deref(), Some("/files/:dir/:name dir=a name=b"));
        assert_eq!(get(&table, "/files/a/b/c").as_deref(), Some("/files/*path path=a/b/c"));
        assert_eq!(get(&table, "/x/y/c").as_deref(), Some("/:a/:b/c a=x b=y"));
        assert_eq!(get(&table, "/files"), None);
    }

    #[test]
    fn a_dead_end_goes_back_to_the_next_choice() {
        let table = table(&[("GET", "/users/me/settings"), ("GET", "/users/:id/posts"), ("GET", "/users/:name/likes")]);
        assert_eq!(get(&table, "/users/me/posts").as_deref(), Some("/users/:id/posts id=me"));
        assert_eq!(get(&table, "/users/me/likes").as_deref(), Some("/users/:name/likes name=me"));
        assert_eq!(get(&table, "/users/me/settings").as_deref(), Some("/users/me/settings"));
        assert_eq!(get(&table, "/users/me/other"), None);
    }

    #[test]
    fn a_route_without_the_method_lets_the_next_route_take_it() {
        let table = table(&[
            ("GET", "/users/me"),
            ("DELETE", "/users/:id"),
            ("PUT", "/users/:name"),
            ("ALL", "/api/*rest"),
            ("GET", "/api/status"),
        ]);
        assert_eq!(found(&table, "DELETE", "/users/me").as_deref(), Some("/users/:id id=me"));
        assert_eq!(found(&table, "HEAD", "/users/me").as_deref(), Some("/users/me"));
        assert_eq!(allow(&table, "POST", "/users/me"), "DELETE, GET, HEAD, OPTIONS, PUT");
        assert_eq!(allow(&table, "OPTIONS", "/users/7"), "DELETE, OPTIONS, PUT");
        assert_eq!(found(&table, "GET", "/api/status").as_deref(), Some("/api/status"));
        assert_eq!(found(&table, "POST", "/api/status").as_deref(), Some("/api/*rest rest=status"));
    }

    #[test]
    fn patterns_can_be_left_out() {
        let table = table(&[("GET", "/static/app.js"), ("GET", "/*path")]);
        assert!(matches!(table.find("/static/app.js", "GET", false), Lookup::Found(..)));
        assert!(matches!(table.find("/static/style.css", "GET", false), Lookup::Missing));
        assert!(matches!(table.find("/static/style.css", "GET", true), Lookup::Found(..)));
    }

    #[test]
    fn method_names_cover_exact_and_pattern_routes() {
        let table = table(&[("GET", "/a"), ("POST", "/b/:id"), ("PURGE", "/c/*path"), ("DELETE", "/d/:id/e")]);
        let mut names = table.method_names();
        names.sort_unstable();
        assert_eq!(names, ["DELETE", "GET", "POST", "PURGE"]);
    }
}
