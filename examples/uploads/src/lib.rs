use std::sync::{Mutex, MutexGuard, PoisonError};

use rexpress::{HttpError, HttpServer, Request, Response, UploadedFile, html_escape};

const PAGE: &str = include_str!("../pages/index.html");

pub const MAX_UPLOAD: usize = 16 * 1024 * 1024;
pub const MAX_FILES: usize = 20;

struct StoredFile {
    id: u64,
    name: String,
    content_type: String,
    note: String,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Files {
    last_id: u64,
    list: Vec<StoredFile>,
}

#[derive(Default)]
struct Store(Mutex<Files>);

impl Store {
    fn files(&self) -> MutexGuard<'_, Files> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, uploads: Vec<UploadedFile>, note: &str) {
        let mut files = self.files();
        for upload in uploads {
            files.last_id += 1;
            let id = files.last_id;
            let UploadedFile { file_name: name, content_type, bytes, .. } = upload;
            files.list.push(StoredFile { id, name, content_type, note: note.to_owned(), bytes });
        }
        let dropped = files.list.len().saturating_sub(MAX_FILES);
        files.list.drain(..dropped);
    }
}

pub fn app() -> HttpServer {
    let mut server = HttpServer::new("127.0.0.1:7886");
    server.set_state(Store::default());

    server.get("/", page);
    server.route("/files").max_body_size(MAX_UPLOAD).post(upload);
    server.get("/files/:id", download);

    server
}

fn page(req: &mut Request, res: &mut Response) {
    let store = req.state::<Store>();
    let mut rows: String = store.files().list.iter().rev().map(row).collect();
    if rows.is_empty() {
        rows = r#"<tr><td colspan="4" class="muted">No files yet</td></tr>"#.to_owned();
    }
    res.html(
        PAGE.replace("{{max_mib}}", &(MAX_UPLOAD / (1024 * 1024)).to_string())
            .replace("{{max_files}}", &MAX_FILES.to_string())
            .replace("{{files}}", &rows),
    );
}

fn row(file: &StoredFile) -> String {
    format!(
        "<tr><td><a href=\"/files/{}\">{}</a></td><td>{}</td><td>{}</td><td>{}</td></tr>\n",
        file.id,
        html_escape(&file.name),
        html_escape(&file.content_type),
        size(file.bytes.len()),
        html_escape(&file.note)
    )
}

fn upload(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let form = req.multipart()?;
    let note = form.field("note").unwrap_or_default().trim().to_owned();
    let files: Vec<UploadedFile> = form.files.into_iter().filter(|file| file.field == "files").collect();
    if files.is_empty() {
        return Err(HttpError::bad_request("choose a file to upload"));
    }
    req.state::<Store>().add(files, &note);
    res.redirect("/");
    Ok(())
}

fn download(req: &mut Request, res: &mut Response) -> rexpress::Result {
    let id: u64 = req.params["id"].parse().map_err(|_| HttpError::not_found("no such file"))?;
    let store = req.state::<Store>();
    let files = store.files();
    let file = files.list.iter().find(|file| file.id == id).ok_or_else(|| HttpError::not_found("no such file"))?;
    res.set_header("Content-Disposition", format!("attachment; filename=\"{}\"", ascii_name(&file.name)))
        .send(file.bytes.clone());
    Ok(())
}

fn ascii_name(name: &str) -> String {
    let name: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || " .-_()".contains(c) { c } else { '_' }).collect();
    if name.trim().is_empty() { "file".to_owned() } else { name }
}

fn size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_name_is_plain_ascii() {
        assert_eq!(ascii_name("cv (2026).pdf"), "cv (2026).pdf");
        assert_eq!(ascii_name("na\"me\r\n;é.txt"), "na_me____.txt");
        assert_eq!(ascii_name(""), "file");
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!([size(512), size(1536), size(5 * 1_048_576)], ["512 B", "1.5 KiB", "5.0 MiB"]);
    }
}
