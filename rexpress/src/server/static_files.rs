use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::http::{Request, Response};

pub(super) struct Mount {
    prefix: String,
    dir: PathBuf,
    max_age: Option<u64>,
    fallback: Option<PathBuf>,
}

impl Mount {
    pub(super) fn new(prefix: &str, dir: &Path) -> Self {
        if !prefix.starts_with('/') {
            panic!("serve_static: the prefix {prefix:?} does not start with '/'");
        }
        if let Some(segment) = prefix.split('/').find(|segment| segment.starts_with([':', '*'])) {
            panic!("serve_static: the prefix {prefix:?} is fixed text, and {segment:?} would not be a parameter");
        }
        let resolved = fs::canonicalize(dir).unwrap_or_else(|e| {
            let cwd = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_else(|_| "?".to_owned());
            panic!("static directory {} not found (current directory: {cwd}): {e}", dir.display())
        });
        if !resolved.is_dir() {
            panic!("static directory {} is not a directory", resolved.display());
        }
        let prefix = prefix.split('/').filter(|segment| !segment.is_empty()).map(|s| format!("/{s}")).collect();
        Self { prefix, dir: resolved, max_age: None, fallback: None }
    }

    fn rest<'p>(&self, path: &'p str) -> Option<&'p str> {
        path.strip_prefix(self.prefix.as_str()).filter(|rest| rest.starts_with('/'))
    }

    fn file(&self, rest: &str) -> Option<PathBuf> {
        let path = resolve_inside(&self.dir, rest)?;
        let file = if path.is_dir() { resolve_inside(&self.dir, &format!("{rest}/index.html"))? } else { path };
        file.is_file().then_some(file)
    }

    fn serve(&self, file: &Path) -> Option<Response> {
        let mut response = Response::new();
        if let Some(secs) = self.max_age {
            response.set_header("Cache-Control", format!("public, max-age={secs}"));
        }
        response.send_file(file).ok()?;
        Some(response)
    }
}

pub struct StaticFiles<'a> {
    mount: &'a mut Mount,
}

impl<'a> StaticFiles<'a> {
    pub(super) fn new(mount: &'a mut Mount) -> Self {
        Self { mount }
    }

    pub fn max_age(self, secs: u64) -> Self {
        self.mount.max_age = Some(secs);
        self
    }

    pub fn fallback(self, file: &str) -> Self {
        let path = resolve_inside(&self.mount.dir, file).filter(|path| path.is_file());
        let path = path.unwrap_or_else(|| {
            panic!("serve_static: the fallback {file:?} is not a file in {}", self.mount.dir.display())
        });
        self.mount.fallback = Some(path);
        self
    }
}

pub(super) struct Mounts(Vec<Mount>);

impl Mounts {
    pub(super) fn new(all: Vec<Mount>) -> Self {
        Self(all)
    }

    fn under<'p>(&self, path: &'p str) -> impl Iterator<Item = (&Mount, &'p str)> {
        self.0.iter().filter_map(move |mount| Some((mount, mount.rest(path)?)))
    }

    pub(super) fn has_file(&self, path: &str) -> bool {
        self.under(path).any(|(mount, rest)| mount.file(rest).is_some())
    }

    pub(super) fn serve(&self, path: &str) -> Option<Response> {
        let (mount, file) = self.under(path).find_map(|(mount, rest)| Some((mount, mount.file(rest)?)))?;
        mount.serve(&file)
    }

    pub(super) fn owns(&self, path: &str) -> bool {
        self.under(path).any(|(mount, _)| !mount.prefix.is_empty())
    }

    pub(super) fn fallback(&self, request: &Request) -> Option<Response> {
        if !accepts_html(request.header("accept")) || last_segment_has_dot(&request.path) {
            return None;
        }
        let mount = self.under(&request.path).map(|(mount, _)| mount).find(|mount| mount.fallback.is_some())?;
        mount.serve(mount.fallback.as_deref()?)
    }

    pub(super) fn not_found(&self) -> Response {
        let page = self.0.iter().find_map(|mount| fs::read_to_string(mount.dir.join("404.html")).ok());
        Response::with_html(404, page.unwrap_or_else(|| "<!doctype html><h1>404 Not Found</h1>".to_owned()))
    }

    pub(super) fn log(&self) {
        if self.0.is_empty() {
            eprintln!("static files: off (see serve_static)");
        }
        for mount in &self.0 {
            eprintln!("static files: {} -> {}/", mount.dir.display(), mount.prefix);
        }
    }
}

fn accepts_html(accept: Option<&str>) -> bool {
    accept.is_some_and(|accept| {
        !accept.starts_with("application/json") && (accept.contains("text/html") || accept.contains("*/*"))
    })
}

fn last_segment_has_dot(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|segment| segment.contains('.'))
}

fn resolve_inside(dir: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = dir.to_path_buf();
    for segment in rel.split('/') {
        match segment {
            "" => continue,
            s if s.starts_with('.') => return None,
            s if s.contains(['\\', '\0']) => return None,
            s => path.push(s),
        }
    }

    let real = fs::canonicalize(&path).ok()?;
    real.starts_with(dir).then_some(real)
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::*;

    #[test]
    fn traversal_is_rejected() {
        let dir = crate::test_support::static_fixture();
        assert!(dir.join("../secret.txt").exists());

        for bad in ["../secret.txt", "/etc/passwd/../../secret.txt", ".hidden"] {
            assert_eq!(resolve_inside(dir, bad), None, "{bad}");
        }
        assert!(resolve_inside(dir, "index.html").is_some());
        assert_eq!(resolve_inside(dir, "/etc/passwd"), None);
        #[cfg(unix)]
        assert_eq!(resolve_inside(dir, "link.txt"), None);
    }

    #[test]
    fn a_prefix_matches_whole_segments() {
        let dir = crate::test_support::static_fixture();
        let assets = Mount::new("/assets/", dir);
        assert_eq!(assets.prefix, "/assets");
        assert_eq!(assets.rest("/assets/app.js"), Some("/app.js"));
        assert_eq!(assets.rest("/assets/"), Some("/"));
        assert_eq!(assets.rest("/assets"), None);
        assert_eq!(assets.rest("/assetsx/app.js"), None);
        assert_eq!(assets.rest("/"), None);

        let root = Mount::new("/", dir);
        assert_eq!(root.prefix, "");
        assert_eq!(root.rest("/app.js"), Some("/app.js"));
        assert_eq!(root.rest("/"), Some("/"));
        assert_eq!(root.rest("*"), None);
        assert_eq!(Mount::new("//a//b/", dir).prefix, "/a/b");
    }

    #[test]
    fn directories_are_tried_in_the_order_of_the_calls() {
        let dir = crate::test_support::static_fixture();
        let mounts = Mounts::new(["/", "/a/b", "/x", "/a"].map(|prefix| Mount::new(prefix, dir)).into());
        let found: Vec<(&str, &str)> =
            mounts.under("/a/b/c").map(|(mount, rest)| (mount.prefix.as_str(), rest)).collect();
        assert_eq!(found, [("", "/a/b/c"), ("/a/b", "/c"), ("/a", "/b/c")]);
    }

    #[test]
    fn a_page_request_is_told_from_one_for_a_file_or_data() {
        let browser = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
        assert!(accepts_html(Some(browser)));
        assert!(accepts_html(Some("*/*")));
        assert!(!accepts_html(Some("application/json, text/plain, */*")));
        assert!(!accepts_html(Some("image/avif,image/webp")));
        assert!(!accepts_html(None));

        assert!(last_segment_has_dot("/assets/app.js"));
        assert!(last_segment_has_dot("/v1.2"));
        assert!(!last_segment_has_dot("/v1.2/notes"));
        assert!(!last_segment_has_dot("/"));
    }

    #[test]
    fn mistakes_in_a_static_directory_panic() {
        let dir = crate::test_support::static_fixture();
        let message = |f: fn(&Path)| {
            let payload = panic::catch_unwind(|| f(dir)).unwrap_err();
            payload.downcast_ref::<String>().cloned().unwrap_or_default()
        };
        assert_eq!(
            message(|dir| _ = Mount::new("assets", dir)),
            r#"serve_static: the prefix "assets" does not start with '/'"#
        );
        assert_eq!(
            message(|dir| _ = Mount::new("/users/:id", dir)),
            r#"serve_static: the prefix "/users/:id" is fixed text, and ":id" would not be a parameter"#
        );
        assert!(message(|dir| _ = Mount::new("/", &dir.join("missing"))).starts_with("static directory "));
        assert!(message(|dir| _ = Mount::new("/", &dir.join("style.css"))).ends_with("is not a directory"));
        assert!(
            message(|dir| _ = StaticFiles::new(&mut Mount::new("/", dir)).fallback("app.html"))
                .starts_with(r#"serve_static: the fallback "app.html" is not a file in "#)
        );
    }
}
