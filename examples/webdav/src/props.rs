use std::{
    fs::{self, Metadata},
    time::UNIX_EPOCH,
};

use rexpress::{HttpError, Request, Response, html_escape, http::format_http_date};

use crate::{
    dav::{Dav, Target, fail},
    locks, xml,
};

pub(crate) const XML: &str = "application/xml; charset=utf-8";

const MULTISTATUS: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">";

const LIVE: [&str; 7] =
    ["displayname", "resourcetype", "getcontentlength", "getlastmodified", "getetag", "supportedlock", "lockdiscovery"];

const SUPPORTED_LOCK: &str =
    "<D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry>";

enum Asked {
    All,
    Names,
    These(Vec<(String, String)>),
}

pub(crate) fn propfind(dav: &Dav, target: &Target, req: &Request, res: &mut Response) -> rexpress::Result {
    let meta = fs::metadata(&target.path).map_err(fail)?;
    let asked = asked(&req.body_str());
    let mut body = MULTISTATUS.to_owned();
    body += &response(dav, target, &meta, &asked);
    if meta.is_dir() && req.header("depth").map(str::trim) != Some("0") {
        for child in dav.children(target).map_err(fail)? {
            if let Ok(meta) = fs::metadata(&child.path) {
                body += &response(dav, &child, &meta, &asked);
            }
        }
    }
    body += "</D:multistatus>";
    res.status(207).content_type(XML).send(body);
    Ok(())
}

pub(crate) fn proppatch(dav: &Dav, target: &Target, req: &Request, res: &mut Response) -> rexpress::Result {
    if !target.path.exists() {
        return Err(HttpError::not_found("not found"));
    }
    dav.locks.check(req, &target.rel, false)?;
    let elements = xml::parse(&req.body_str());
    let props: String = elements
        .iter()
        .filter(|element| element.parent.is_some_and(|parent| elements[parent].is_dav("prop")))
        .map(|element| empty(&element.ns, &element.name))
        .collect();
    let href = dav.href(&target.rel, target.path.is_dir());
    let stats = propstat(&props, "200 OK");
    let body = format!("{MULTISTATUS}<D:response><D:href>{href}</D:href>{stats}</D:response></D:multistatus>");
    res.status(207).content_type(XML).send(body);
    Ok(())
}

fn asked(body: &str) -> Asked {
    let elements = xml::parse(body);
    if elements.iter().any(|element| element.is_dav("propname")) {
        return Asked::Names;
    }
    let Some(prop) = elements.iter().position(|element| element.is_dav("prop")) else {
        return Asked::All;
    };
    let names = elements.into_iter().filter(|element| element.parent == Some(prop));
    Asked::These(names.map(|element| (element.ns, element.name)).collect())
}

fn response(dav: &Dav, target: &Target, meta: &Metadata, asked: &Asked) -> String {
    let (mut found, mut missing) = (String::new(), String::new());
    match asked {
        Asked::All => LIVE.iter().filter_map(|name| value(dav, target, meta, name)).for_each(|xml| found += &xml),
        Asked::Names => LIVE
            .iter()
            .filter(|name| value(dav, target, meta, name).is_some())
            .for_each(|name| found += &format!("<D:{name}/>")),
        Asked::These(names) => {
            for (ns, name) in names {
                match value(dav, target, meta, name).filter(|_| ns == "DAV:") {
                    Some(xml) => found += &xml,
                    None => missing += &empty(ns, name),
                }
            }
        }
    }
    let href = dav.href(&target.rel, meta.is_dir());
    let stats = propstat(&found, "200 OK") + &propstat(&missing, "404 Not Found");
    format!("<D:response><D:href>{href}</D:href>{stats}</D:response>")
}

fn value(dav: &Dav, target: &Target, meta: &Metadata, name: &str) -> Option<String> {
    let file = !meta.is_dir();
    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
    let text = match name {
        "displayname" => {
            let name = target.rel.rsplit('/').next().filter(|name| !name.is_empty());
            html_escape(name.unwrap_or(dav.prefix.trim_start_matches('/')))
        }
        "resourcetype" if file => String::new(),
        "resourcetype" => "<D:collection/>".to_owned(),
        "getcontentlength" if file => meta.len().to_string(),
        "getlastmodified" => format_http_date(modified),
        "getetag" if file => {
            let nanos = modified.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos());
            format!("\"{:x}-{nanos:x}\"", meta.len())
        }
        "supportedlock" => SUPPORTED_LOCK.to_owned(),
        "lockdiscovery" => dav.locks.on(&target.rel).map(|lock| locks::active(&lock)).unwrap_or_default(),
        _ => return None,
    };
    Some(format!("<D:{name}>{text}</D:{name}>"))
}

fn empty(ns: &str, name: &str) -> String {
    format!(r#"<{name} xmlns="{}"/>"#, html_escape(ns))
}

fn propstat(props: &str, status: &str) -> String {
    if props.is_empty() {
        return String::new();
    }
    format!("<D:propstat><D:prop>{props}</D:prop><D:status>HTTP/1.1 {status}</D:status></D:propstat>")
}
