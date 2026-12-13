use std::{
    collections::HashMap,
    fs,
    hash::{BuildHasher, RandomState},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use rexpress::{HttpError, Request, Response, html_escape};

use crate::{
    dav::{Dav, Target, fail, inside, parent_exists},
    props::XML,
    xml,
};

const MAX_TIMEOUT: u64 = 3600;

#[derive(Clone)]
pub(crate) struct Lock {
    token: String,
    owner: String,
    root: String,
    deep: bool,
    seconds: u64,
    expires: Instant,
}

type Table = HashMap<String, Lock>;

#[derive(Default)]
pub(crate) struct Locks(Mutex<Table>);

impl Locks {
    fn table(&self) -> MutexGuard<'_, Table> {
        let mut table = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        table.retain(|_, lock| lock.expires > now);
        table
    }

    pub(crate) fn check(&self, req: &Request, rel: &str, members: bool) -> rexpress::Result {
        if blocked(&self.table(), &submitted(req), rel, members) {
            return Err(HttpError::new(423, "locked"));
        }
        Ok(())
    }

    pub(crate) fn forget(&self, rel: &str) {
        self.table().retain(|path, _| !inside(path, rel));
    }

    pub(crate) fn on(&self, rel: &str) -> Option<Lock> {
        self.table().iter().find(|(path, lock)| covers(path, lock, rel)).map(|(_, lock)| lock.clone())
    }
}

pub(crate) fn lock(dav: &Dav, target: &Target, req: &Request, res: &mut Response) -> rexpress::Result {
    let tokens = submitted(req);
    let seconds = timeout(req.header("timeout"));
    let mut table = dav.locks.table();

    if req.body.is_empty() {
        let lock = table
            .iter_mut()
            .find(|(path, lock)| covers(path, lock, &target.rel) && tokens.contains(&lock.token.as_str()))
            .map(|(_, lock)| lock)
            .ok_or_else(|| HttpError::new(412, "no lock of yours to refresh"))?;
        lock.seconds = seconds;
        lock.expires = Instant::now() + Duration::from_secs(seconds);
        answer(res, 200, lock);
        return Ok(());
    }

    let deep = req.header("depth").is_none_or(|depth| depth.trim().eq_ignore_ascii_case("infinity"));
    if blocked(&table, &tokens, &target.rel, deep) {
        return Err(HttpError::new(423, "locked"));
    }
    let created = !target.path.exists();
    if created {
        parent_exists(target)?;
        fs::write(&target.path, b"").map_err(fail)?;
    }
    let owner = xml::parse(&req.body_str()).into_iter().find(|element| element.is_dav("owner"));
    let lock = Lock {
        token: new_token(),
        owner: owner.map(|owner| owner.text.trim().to_owned()).unwrap_or_default(),
        root: dav.href(&target.rel, target.path.is_dir()),
        deep,
        seconds,
        expires: Instant::now() + Duration::from_secs(seconds),
    };
    res.set_header("Lock-Token", format!("<{}>", lock.token));
    answer(res, if created { 201 } else { 200 }, &lock);
    table.insert(target.rel.clone(), lock);
    Ok(())
}

pub(crate) fn unlock(dav: &Dav, target: &Target, req: &Request, res: &mut Response) -> rexpress::Result {
    let token = req
        .header("lock-token")
        .map(|token| token.trim().trim_start_matches('<').trim_end_matches('>'))
        .ok_or_else(|| HttpError::bad_request("no Lock-Token header"))?;
    let mut table = dav.locks.table();
    let path = table
        .iter()
        .find(|(path, lock)| lock.token == token && covers(path, lock, &target.rel))
        .map(|(path, _)| path.clone())
        .ok_or_else(|| HttpError::conflict("no such lock here"))?;
    table.remove(&path);
    res.status(204);
    Ok(())
}

pub(crate) fn active(lock: &Lock) -> String {
    let depth = if lock.deep { "infinity" } else { "0" };
    format!(
        "<D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope>\
         <D:depth>{depth}</D:depth><D:owner>{}</D:owner><D:timeout>Second-{}</D:timeout>\
         <D:locktoken><D:href>{}</D:href></D:locktoken><D:lockroot><D:href>{}</D:href></D:lockroot>\
         </D:activelock>",
        html_escape(&lock.owner),
        lock.seconds,
        lock.token,
        lock.root
    )
}

fn answer(res: &mut Response, status: u16, lock: &Lock) {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <D:prop xmlns:D=\"DAV:\"><D:lockdiscovery>{}</D:lockdiscovery></D:prop>",
        active(lock)
    );
    res.status(status).content_type(XML).send(body);
}

fn covers(path: &str, lock: &Lock, rel: &str) -> bool {
    path == rel || lock.deep && inside(rel, path)
}

fn blocked(table: &Table, tokens: &[&str], rel: &str, members: bool) -> bool {
    table.iter().any(|(path, lock)| {
        let reaches = covers(path, lock, rel) || members && inside(path, rel);
        reaches && !tokens.contains(&lock.token.as_str())
    })
}

fn submitted(req: &Request) -> Vec<&str> {
    let Some(header) = req.header("if") else { return Vec::new() };
    header
        .split('<')
        .filter_map(|part| part.split_once('>'))
        .map(|(token, _)| token)
        .filter(|token| token.starts_with("opaquelocktoken:"))
        .collect()
}

fn timeout(header: Option<&str>) -> u64 {
    header
        .and_then(|header| header.split(',').find_map(|part| part.trim().strip_prefix("Second-")?.parse().ok()))
        .map_or(MAX_TIMEOUT, |seconds: u64| seconds.min(MAX_TIMEOUT))
}

fn new_token() -> String {
    let random = || RandomState::new().hash_one(Instant::now());
    let (a, b) = (random(), random());
    format!(
        "opaquelocktoken:{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        a >> 32,
        a >> 16 & 0xffff,
        a & 0xffff,
        b >> 48,
        b & 0xffff_ffff_ffff
    )
}
