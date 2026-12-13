use rexpress::testing::{TestClient, TestResponse};
use uploads::{MAX_FILES, MAX_UPLOAD, app};

const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

fn expect_redirect_home(res: &TestResponse) {
    assert!((300..400).contains(&res.status()), "{res:?}");
    res.expect_header("location", "/");
}

#[test]
fn the_page_has_the_form_and_no_files_yet() {
    let res = TestClient::new(app()).get("/").send();
    res.expect_status(200).expect_header("content-type", "text/html; charset=utf-8");
    let page = res.text();
    assert!(page.contains(r#"<form method="post" action="/files" enctype="multipart/form-data">"#));
    assert!(page.contains("up to 16 MiB at once") && page.contains("No files yet"));
}

#[test]
fn uploaded_files_are_listed_and_downloaded() {
    let client = TestClient::new(app());
    let res = client
        .post("/files")
        .field("note", "<b>trip</b>")
        .attach("files", "beach <1>.png", PNG)
        .attach("files", "notes.txt", "hello")
        .send();
    expect_redirect_home(&res);

    let page = client.get("/").send().text().into_owned();
    let png_row = concat!(
        r#"<a href="/files/1">beach &lt;1&gt;.png</a></td><td>image/png</td><td>8 B</td>"#,
        "<td>&lt;b&gt;trip&lt;/b&gt;</td>"
    );
    assert!(page.contains(png_row), "{page}");
    assert!(page.contains(r#"<a href="/files/2">notes.txt</a>"#) && !page.contains("No files yet"));

    let file = client.get("/files/1").send();
    file.expect_status(200)
        .expect_header("content-type", "application/octet-stream")
        .expect_header("content-disposition", r#"attachment; filename="beach _1_.png""#);
    assert_eq!(file.body(), PNG);
    assert_eq!(client.get("/files/2").send().text(), "hello");
    client.get("/files/3").send().expect_status(404);
}

#[test]
fn the_upload_route_takes_more_than_the_rest_of_the_server() {
    let client = TestClient::new(app());
    let two_mib = vec![b'x'; 2 * 1024 * 1024];

    expect_redirect_home(&client.post("/files").attach("files", "big.bin", &two_mib).send());
    client.post("/").body(two_mib).send().expect_status(413);
    client.post("/files").attach("files", "huge.bin", vec![b'x'; MAX_UPLOAD]).send().expect_status(413);
}

#[test]
fn a_form_without_a_file_gets_400_and_a_plain_form_415() {
    let client = TestClient::new(app());

    let res = client.post("/files").field("note", "no file").attach("files", "", "").send();
    res.expect_status(400);
    assert_eq!(res.text(), r#"{"error":"choose a file to upload"}"#);
    client.post("/files").form([("note", "x")]).send().expect_status(415);
}

#[test]
fn only_the_newest_files_are_kept() {
    let client = TestClient::new(app());
    for n in 0..=MAX_FILES {
        expect_redirect_home(&client.post("/files").attach("files", &format!("{n}.txt"), n.to_string()).send());
    }
    client.get("/files/1").send().expect_status(404);
    assert_eq!(client.get("/files/2").send().text(), "1");
    assert_eq!(client.get(&format!("/files/{}", MAX_FILES + 1)).send().text(), MAX_FILES.to_string());
}
