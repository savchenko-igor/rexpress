use std::{env, fs, path::PathBuf, process};

use rexpress::testing::{TestClient, TestRequest};
use webdav::app;

const LOCK: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype>
<D:owner><D:href>http://www.apple.com/webdav_fs/</D:href></D:owner></D:lockinfo>"#;

struct Drive {
    root: PathBuf,
    client: TestClient,
}

impl Drive {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("rexpress-webdav-{}-{name}", process::id()));
        _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { client: TestClient::new(app(&root, "ann", "secret")), root }
    }

    fn send(&self, method: &str, path: &str) -> TestRequest<'_> {
        self.client.request(method, path).digest_auth("ann", "secret")
    }

    fn file(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.root.join(rel)).ok()
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_file_far_over_the_body_limit_goes_in_through_put_and_xml_over_it_does_not() {
    let drive = Drive::new("big");
    let big: Vec<u8> = (0..3 * 1024 * 1024).map(|i| (i % 251) as u8).collect();

    drive.send("PUT", "/webdav/big.bin").body(big.clone()).send().expect_status(201);
    assert!(fs::read(drive.root.join("big.bin")).unwrap() == big);
    drive.send("PUT", "/webdav/big.bin").body("small").send().expect_status(204);
    assert_eq!(drive.file("big.bin").as_deref(), Some("small"));
    drive.send("PROPFIND", "/webdav/").body(big).send().expect_status(413);
    let names: Vec<_> = fs::read_dir(&drive.root).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(names, ["big.bin"]);
}

#[test]
fn the_drive_asks_for_the_user_and_the_home_page_does_not() {
    let drive = Drive::new("auth");

    drive.client.get("/").send().expect_status(200);
    let asked = drive.client.request("PROPFIND", "/webdav/").send();
    asked.expect_status(401);
    let challenge = asked.header("www-authenticate").unwrap();
    assert!(challenge.starts_with(r#"Digest realm="WebDAV", nonce=""#) && challenge.ends_with(r#"qop="auth""#));
    drive.client.request("PROPFIND", "/webdav/").digest_auth("ann", "wrong").send().expect_status(401);
    drive
        .send("OPTIONS", "/webdav/")
        .send()
        .expect_status(200)
        .expect_header("dav", "1, 2")
        .expect_header("allow", "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, PROPFIND, PROPPATCH, LOCK, UNLOCK")
        .expect_header("ms-author-via", "DAV");
    drive.send("SEARCH", "/webdav/").send().expect_status(405);
}

#[test]
fn files_go_up_into_folders_and_come_back() {
    let drive = Drive::new("files");

    drive.send("PUT", "/webdav/notes/a.txt").body("hello").send().expect_status(409);
    drive.send("MKCOL", "/webdav/notes").send().expect_status(201);
    drive.send("MKCOL", "/webdav/notes").send().expect_status(405);
    drive.send("MKCOL", "/webdav/x/y").send().expect_status(409);
    drive.send("PUT", "/webdav/notes/a.txt").body("hello").send().expect_status(201);
    drive.send("PUT", "/webdav/notes/a.txt").body("hello again").send().expect_status(204);
    drive.send("PUT", "/webdav/notes").body("x").send().expect_status(405);

    assert_eq!(drive.file("notes/a.txt").as_deref(), Some("hello again"));
    assert_eq!(drive.send("GET", "/webdav/notes/a.txt").send().text(), "hello again");
    drive.send("GET", "/webdav/notes/b.txt").send().expect_status(404);
}

#[test]
fn a_browser_gets_a_folder_as_links() {
    let drive = Drive::new("browser");
    drive.send("MKCOL", "/webdav/my%20notes").send().expect_status(201);
    drive.send("PUT", "/webdav/my%20notes/%D0%BF%D0%BB%D0%B0%D0%BD.txt").body("1").send().expect_status(201);

    let page = drive.send("GET", "/webdav/my%20notes/").send();
    page.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    assert!(page.text().contains(r#"<li><a href="/webdav/">../</a></li>"#), "{}", page.text());
    assert!(page.text().contains(r#"<li><a href="/webdav/my%20notes/%D0%BF%D0%BB%D0%B0%D0%BD.txt">план.txt</a></li>"#));
    assert!(drive.send("GET", "/webdav").send().text().contains(r#"<a href="/webdav/my%20notes/">my notes/</a>"#));
}

#[test]
fn propfind_lists_a_folder_one_level_deep() {
    let drive = Drive::new("propfind");
    drive.send("MKCOL", "/webdav/notes").send().expect_status(201);
    drive.send("PUT", "/webdav/notes/a%20b.txt").body("hello").send().expect_status(201);
    drive.send("MKCOL", "/webdav/notes/old").send().expect_status(201);
    drive.send("PUT", "/webdav/notes/old/deep.txt").body("deep").send().expect_status(201);

    let listing = drive.send("PROPFIND", "/webdav/notes").header("Depth", "1").send();
    listing.expect_status(207).expect_header("content-type", "application/xml; charset=utf-8");
    let xml = listing.text();
    let hrefs: Vec<&str> = xml.split("<D:href>").skip(1).filter_map(|rest| rest.split_once('<')).map(|h| h.0).collect();
    assert_eq!(hrefs, ["/webdav/notes/", "/webdav/notes/a%20b.txt", "/webdav/notes/old/"]);
    assert!(xml.contains("<D:displayname>a b.txt</D:displayname><D:resourcetype></D:resourcetype>"));
    assert!(xml.contains("<D:getcontentlength>5</D:getcontentlength>"));
    assert!(xml.contains("<D:displayname>old</D:displayname><D:resourcetype><D:collection/></D:resourcetype>"));

    let one = drive.send("PROPFIND", "/webdav/notes").header("Depth", "0").send().text().into_owned();
    assert_eq!(one.matches("<D:response>").count(), 1);
    drive.send("PROPFIND", "/webdav/missing").send().expect_status(404);
}

#[test]
fn propfind_answers_the_props_it_was_asked_for() {
    let drive = Drive::new("props");
    drive.send("PUT", "/webdav/a.txt").body("hello").send().expect_status(201);

    let asked = r#"<?xml version="1.0"?><a:propfind xmlns:a="DAV:"><a:prop>
        <a:getcontentlength/><a:quota-used-bytes/><x:color xmlns:x="urn:paint"/></a:prop></a:propfind>"#;
    let xml = drive.send("PROPFIND", "/webdav/a.txt").header("Depth", "0").body(asked).send().text().into_owned();
    assert_eq!(
        xml,
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\
         <D:response><D:href>/webdav/a.txt</D:href>\
         <D:propstat><D:prop><D:getcontentlength>5</D:getcontentlength></D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat>\
         <D:propstat><D:prop><quota-used-bytes xmlns=\"DAV:\"/><color xmlns=\"urn:paint\"/></D:prop>\
         <D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>\
         </D:response></D:multistatus>"
    );

    let names = r#"<D:propfind xmlns:D="DAV:"><D:propname/></D:propfind>"#;
    let xml = drive.send("PROPFIND", "/webdav/a.txt").header("Depth", "0").body(names).send().text().into_owned();
    assert!(xml.contains("<D:getetag/><D:supportedlock/>"), "{xml}");

    let patch = r#"<D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:schemas-microsoft-com:"><D:set><D:prop>
        <Z:Win32LastModifiedTime>Wed, 01 Dec 2026 10:00:00 GMT</Z:Win32LastModifiedTime>
        </D:prop></D:set></D:propertyupdate>"#;
    let patched = drive.send("PROPPATCH", "/webdav/a.txt").body(patch).send();
    patched.expect_status(207);
    assert!(patched.text().contains(r#"<Win32LastModifiedTime xmlns="urn:schemas-microsoft-com:"/>"#));
}

#[test]
fn copy_and_move_go_to_the_destination() {
    let drive = Drive::new("copy");
    drive.send("MKCOL", "/webdav/a").send().expect_status(201);
    drive.send("PUT", "/webdav/a/one.txt").body("1").send().expect_status(201);
    let to = |method: &str, from: &str, destination: &str| drive.send(method, from).header("Destination", destination);

    to("COPY", "/webdav/a", "http://localhost:7887/webdav/b").send().expect_status(201);
    assert_eq!(drive.file("b/one.txt").as_deref(), Some("1"));
    to("COPY", "/webdav/a/one.txt", "/webdav/b/one.txt").header("Overwrite", "F").send().expect_status(412);
    to("COPY", "/webdav/a/one.txt", "/webdav/b/one.txt").send().expect_status(204);

    to("MOVE", "/webdav/b/one.txt", "http://localhost/webdav/b/two%20words.txt").send().expect_status(201);
    assert_eq!(drive.file("b/two words.txt").as_deref(), Some("1"));
    assert_eq!(drive.file("b/one.txt"), None);

    to("MOVE", "/webdav/a", "http://localhost/elsewhere/a").send().expect_status(502);
    to("MOVE", "/webdav/a", "/webdav/a/inside").send().expect_status(403);
    to("MOVE", "/webdav/a", "/webdav/no/such/folder").send().expect_status(409);
    to("MOVE", "/webdav/a", "/webdav/%2e%2e/etc").send().expect_status(400);
    to("COPY", "/webdav/missing", "/webdav/c").send().expect_status(404);
    drive.send("COPY", "/webdav/a").send().expect_status(400);
}

#[test]
fn delete_takes_a_folder_with_its_files() {
    let drive = Drive::new("delete");
    drive.send("MKCOL", "/webdav/a").send().expect_status(201);
    drive.send("PUT", "/webdav/a/one.txt").body("1").send().expect_status(201);

    drive.send("DELETE", "/webdav/a").send().expect_status(204);
    assert!(!drive.root.join("a").exists());
    drive.send("DELETE", "/webdav/a").send().expect_status(404);
    drive.send("DELETE", "/webdav/").send().expect_status(403);
}

#[test]
fn a_locked_file_takes_writes_only_with_its_token() {
    let drive = Drive::new("locks");

    let locked = drive.send("LOCK", "/webdav/new.txt").header("Timeout", "Second-600").body(LOCK).send();
    locked.expect_status(201).expect_header("content-type", "application/xml; charset=utf-8");
    assert_eq!(drive.file("new.txt").as_deref(), Some(""), "LOCK makes an empty file");
    let token = locked.header("lock-token").unwrap().trim_matches(['<', '>']).to_owned();
    assert!(token.starts_with("opaquelocktoken:"), "{token}");
    let xml = locked.text();
    assert!(xml.contains("<D:owner>http://www.apple.com/webdav_fs/</D:owner><D:timeout>Second-600</D:timeout>"));
    assert!(xml.contains(&format!("<D:locktoken><D:href>{token}</D:href></D:locktoken>")));

    let with_token = format!("(<{token}>)");
    drive.send("PUT", "/webdav/new.txt").body("mine").send().expect_status(423);
    drive.send("PUT", "/webdav/new.txt").header("If", &with_token).body("mine").send().expect_status(204);
    drive.send("DELETE", "/webdav/new.txt").send().expect_status(423);
    drive.send("LOCK", "/webdav/new.txt").body(LOCK).send().expect_status(423);

    let refresh = drive.send("LOCK", "/webdav/new.txt").header("If", &with_token);
    let refreshed = refresh.header("Timeout", "Infinite").send();
    refreshed.expect_status(200);
    assert!(refreshed.text().contains("<D:timeout>Second-3600</D:timeout>"));
    let found = drive.send("PROPFIND", "/webdav/new.txt").header("Depth", "0").send();
    assert!(found.text().contains(&token));

    drive.send("UNLOCK", "/webdav/new.txt").header("Lock-Token", "<opaquelocktoken:other>").send().expect_status(409);
    drive.send("UNLOCK", "/webdav/new.txt").header("Lock-Token", &format!("<{token}>")).send().expect_status(204);
    drive.send("PUT", "/webdav/new.txt").body("anyone").send().expect_status(204);
}

#[test]
fn a_locked_folder_keeps_its_files_too() {
    let drive = Drive::new("folder-lock");
    drive.send("MKCOL", "/webdav/a").send().expect_status(201);
    let locked = drive.send("LOCK", "/webdav/a").body(LOCK).send();
    locked.expect_status(200);
    let token = locked.header("lock-token").unwrap().to_owned();

    drive.send("PUT", "/webdav/a/one.txt").body("1").send().expect_status(423);
    drive.send("PUT", "/webdav/a/one.txt").header("If", &format!("({token})")).body("1").send().expect_status(201);
    drive.send("DELETE", "/webdav/a/one.txt").send().expect_status(423);
    drive.send("MOVE", "/webdav/a").header("Destination", "/webdav/b").send().expect_status(423);
}
