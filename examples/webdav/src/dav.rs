use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use rexpress::{HttpError, Next, Request, Response, html_escape};

use crate::{locks, locks::Locks, props};

const METHODS: &str = "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, PROPFIND, PROPPATCH, LOCK, UNLOCK";

pub struct Drive(Arc<Dav>);

pub fn webdav(prefix: &str, root: impl Into<PathBuf>) -> Drive {
    let prefix = prefix.trim_end_matches('/').to_owned();
    Drive(Arc::new(Dav { prefix, root: root.into(), locks: Locks::default(), uploads: AtomicU64::new(0) }))
}

impl Drive {
    pub fn uploads(
        &self,
    ) -> impl Fn(&mut Request, &mut Response, Next<'_>) -> rexpress::Result + Send + Sync + 'static {
        let dav = Arc::clone(&self.0);
        move |req, res, next| {
            if req.method == "PUT" {
                return dav.handle(req, res);
            }
            next.run(req, res);
            Ok(())
        }
    }

    pub fn requests(
        &self,
    ) -> impl Fn(&mut Request, &mut Response, Next<'_>) -> rexpress::Result + Send + Sync + 'static {
        let dav = Arc::clone(&self.0);
        move |req, res, _next| dav.handle(req, res)
    }
}

pub(crate) struct Dav {
    pub(crate) prefix: String,
    root: PathBuf,
    pub(crate) locks: Locks,
    uploads: AtomicU64,
}

pub(crate) struct Target {
    pub(crate) rel: String,
    pub(crate) path: PathBuf,
}

impl Dav {
    fn handle(&self, req: &mut Request, res: &mut Response) -> rexpress::Result {
        let target = self.target(&req.path).ok_or_else(|| HttpError::not_found("not found"))?;
        match req.method.as_str() {
            "OPTIONS" => options(res),
            "GET" | "HEAD" => self.get(&target, res),
            "PUT" => self.put(&target, req, res),
            "DELETE" => self.delete(&target, req, res),
            "MKCOL" => self.mkcol(&target, req, res),
            "COPY" | "MOVE" => self.copy_or_move(&target, req, res),
            "PROPFIND" => props::propfind(self, &target, req, res),
            "PROPPATCH" => props::proppatch(self, &target, req, res),
            "LOCK" => locks::lock(self, &target, req, res),
            "UNLOCK" => locks::unlock(self, &target, req, res),
            _ => {
                res.set_header("Allow", METHODS);
                Err(HttpError::new(405, "method not allowed"))
            }
        }
    }

    fn target(&self, path: &str) -> Option<Target> {
        let rel = path.strip_prefix(&self.prefix)?;
        if !rel.is_empty() && !rel.starts_with('/') {
            return None;
        }
        let rel = rel.trim_matches('/').to_owned();
        let path = if rel.is_empty() { self.root.clone() } else { self.root.join(&rel) };
        Some(Target { rel, path })
    }

    fn destination(&self, req: &Request) -> rexpress::Result<Target> {
        let header = req.header("destination").ok_or_else(|| HttpError::bad_request("no Destination header"))?;
        let path = match header.split_once("://") {
            Some((_, rest)) => rest.find('/').map_or("/", |slash| &rest[slash..]),
            None => header,
        };
        let path = path.split(['?', '#']).next().unwrap_or_default();
        let path = decode_path(path).ok_or_else(|| HttpError::bad_request("the Destination is not a path"))?;
        self.target(&path).ok_or_else(|| HttpError::new(502, "the Destination is not on this drive"))
    }

    pub(crate) fn children(&self, folder: &Target) -> io::Result<Vec<Target>> {
        let mut names: Vec<String> =
            fs::read_dir(&folder.path)?.filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect();
        names.sort();
        let child = |name: String| Target {
            path: folder.path.join(&name),
            rel: if folder.rel.is_empty() { name } else { format!("{}/{name}", folder.rel) },
        };
        Ok(names.into_iter().map(child).collect())
    }

    pub(crate) fn href(&self, rel: &str, folder: bool) -> String {
        let mut href = self.prefix.clone();
        for segment in rel.split('/').filter(|segment| !segment.is_empty()) {
            href.push('/');
            for byte in segment.bytes() {
                if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                    href.push(char::from(byte));
                } else {
                    href.push_str(&format!("%{byte:02X}"));
                }
            }
        }
        if folder {
            href.push('/');
        }
        href
    }

    fn get(&self, target: &Target, res: &mut Response) -> rexpress::Result {
        if !target.path.is_dir() {
            return res.send_file(&target.path).map_err(fail);
        }
        let mut rows = String::new();
        if !target.rel.is_empty() {
            let parent = target.rel.rsplit_once('/').map_or("", |(parent, _)| parent);
            rows += &format!(r#"<li><a href="{}">../</a></li>"#, self.href(parent, true));
        }
        for child in self.children(target).map_err(fail)? {
            let folder = child.path.is_dir();
            let name = child.rel.rsplit('/').next().unwrap_or_default();
            let (href, slash) = (self.href(&child.rel, folder), if folder { "/" } else { "" });
            rows += &format!(r#"<li><a href="{href}">{}{slash}</a></li>"#, html_escape(name));
        }
        let title = html_escape(&format!("{}/{}", self.prefix, target.rel));
        res.html(format!("<!DOCTYPE html>\n<title>{title}</title>\n<h1>{title}</h1>\n<ul>{rows}</ul>\n"));
        Ok(())
    }

    fn put(&self, target: &Target, req: &mut Request, res: &mut Response) -> rexpress::Result {
        if target.path.is_dir() {
            return Err(HttpError::new(405, "a folder can not be written"));
        }
        parent_exists(target)?;
        self.locks.check(req, &target.rel, false)?;
        let created = !target.path.exists();
        let part = target.path.with_file_name(format!(".upload-{}", self.uploads.fetch_add(1, Ordering::Relaxed)));
        let saved = File::create(&part)
            .and_then(|mut file| io::copy(&mut req.body_reader(), &mut file))
            .and_then(|_| fs::rename(&part, &target.path));
        if let Err(error) = saved {
            _ = fs::remove_file(&part);
            return Err(fail(error));
        }
        res.status(if created { 201 } else { 204 });
        Ok(())
    }

    fn delete(&self, target: &Target, req: &Request, res: &mut Response) -> rexpress::Result {
        if target.rel.is_empty() {
            return Err(HttpError::forbidden("the root folder stays"));
        }
        self.locks.check(req, &target.rel, true)?;
        remove(&target.path).map_err(fail)?;
        self.locks.forget(&target.rel);
        res.status(204);
        Ok(())
    }

    fn mkcol(&self, target: &Target, req: &Request, res: &mut Response) -> rexpress::Result {
        if !req.body.is_empty() {
            return Err(HttpError::new(415, "MKCOL takes no body"));
        }
        if target.path.exists() {
            return Err(HttpError::new(405, "it already exists"));
        }
        parent_exists(target)?;
        self.locks.check(req, &target.rel, false)?;
        fs::create_dir(&target.path).map_err(fail)?;
        res.status(201);
        Ok(())
    }

    fn copy_or_move(&self, from: &Target, req: &Request, res: &mut Response) -> rexpress::Result {
        let to = self.destination(req)?;
        let moving = req.method == "MOVE";
        if !from.path.exists() {
            return Err(HttpError::not_found("not found"));
        }
        if to.rel.is_empty() || inside(&to.rel, &from.rel) {
            return Err(HttpError::forbidden("the destination is the source or inside it"));
        }
        let existed = to.path.exists();
        if existed && req.header("overwrite").is_some_and(|overwrite| overwrite.trim().eq_ignore_ascii_case("f")) {
            return Err(HttpError::new(412, "the destination exists"));
        }
        parent_exists(&to)?;
        self.locks.check(req, &to.rel, true)?;
        if moving {
            self.locks.check(req, &from.rel, true)?;
        }
        if existed {
            remove(&to.path).map_err(fail)?;
        }
        if moving {
            fs::rename(&from.path, &to.path).map_err(fail)?;
            self.locks.forget(&from.rel);
        } else {
            copy(&from.path, &to.path, req.header("depth") == Some("0")).map_err(fail)?;
        }
        res.status(if existed { 204 } else { 201 });
        Ok(())
    }
}

pub(crate) fn inside(rel: &str, folder: &str) -> bool {
    folder.is_empty() || rel.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub(crate) fn parent_exists(target: &Target) -> rexpress::Result {
    match target.path.parent() {
        Some(parent) if parent.is_dir() => Ok(()),
        _ => Err(HttpError::conflict("the parent folder does not exist")),
    }
}

pub(crate) fn fail(error: io::Error) -> HttpError {
    match error.kind() {
        io::ErrorKind::NotFound => HttpError::not_found("not found"),
        io::ErrorKind::PermissionDenied => HttpError::forbidden("forbidden"),
        io::ErrorKind::StorageFull => HttpError::new(507, "the disk is full"),
        io::ErrorKind::TimedOut => HttpError::new(408, "the upload paused for too long"),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData => HttpError::bad_request("the upload broke off"),
        _ => error.into(),
    }
}

fn options(res: &mut Response) -> rexpress::Result {
    res.set_header("DAV", "1, 2").set_header("MS-Author-Via", "DAV").set_header("Allow", METHODS);
    Ok(())
}

fn remove(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

fn copy(from: &Path, to: &Path, shallow: bool) -> io::Result<()> {
    if !from.is_dir() {
        return fs::copy(from, to).map(drop);
    }
    fs::create_dir(to)?;
    if shallow {
        return Ok(());
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy(&entry.path(), &to.join(entry.file_name()), false)?;
    }
    Ok(())
}

fn decode_path(raw: &str) -> Option<String> {
    let mut path = String::new();
    for segment in raw.split('/').filter(|segment| !segment.is_empty()) {
        let segment = percent_decode(segment)?;
        if matches!(segment.as_str(), "." | "..") || segment.contains(['/', '\\', '\0']) {
            return None;
        }
        path.push('/');
        path.push_str(&segment);
    }
    if path.is_empty() {
        path.push('/');
    }
    Some(path)
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = tail.get(..2).filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}
