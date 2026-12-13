use crate::HttpError;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Multipart {
    pub fields: Vec<(String, String)>,
    pub files: Vec<UploadedFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadedFile {
    pub field: String,
    pub file_name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

impl Multipart {
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    pub fn file(&self, name: &str) -> Option<&UploadedFile> {
        self.files.iter().find(|file| file.field == name)
    }
}

enum After {
    Part(usize),
    End,
}

pub(crate) fn parse(content_type: Option<&str>, body: &[u8]) -> Result<Multipart, HttpError> {
    let boundary = boundary(content_type.unwrap_or_default())?;
    let delimiter = [b"\r\n--", boundary.as_bytes()].concat();
    let dash_boundary = &delimiter[2..];
    let first = if body.starts_with(dash_boundary) { after_delimiter(body, dash_boundary.len()) } else { None };
    let mut next = first
        .or_else(|| next_delimiter(body, 0, &delimiter).map(|(_, after)| after))
        .ok_or_else(|| invalid("the body has no boundary line"))?;

    let mut form = Multipart::default();
    while let After::Part(start) = next {
        let (end, after) =
            next_delimiter(body, start, &delimiter).ok_or_else(|| invalid("the body ends before the last boundary"))?;
        add_part(&mut form, body, start, end)?;
        next = after;
    }
    Ok(form)
}

fn boundary(content_type: &str) -> Result<String, HttpError> {
    let (essence, params) = content_type.split_once(';').unwrap_or((content_type, ""));
    if !essence.trim().eq_ignore_ascii_case("multipart/form-data") {
        return Err(HttpError::new(415, "expected a multipart body with Content-Type: multipart/form-data"));
    }
    parameters(params)
        .and_then(|params| params.into_iter().find(|(key, _)| key == "boundary"))
        .map(|(_, boundary)| boundary)
        .filter(|boundary| !boundary.is_empty())
        .ok_or_else(|| invalid("Content-Type has no boundary"))
}

fn next_delimiter(body: &[u8], mut from: usize, delimiter: &[u8]) -> Option<(usize, After)> {
    loop {
        let at = from + find(&body[from..], delimiter)?;
        if let Some(after) = after_delimiter(body, at + delimiter.len()) {
            return Some((at, after));
        }
        from = at + 1;
    }
}

fn after_delimiter(body: &[u8], end: usize) -> Option<After> {
    let rest = &body[end..];
    if rest.starts_with(b"--") {
        return Some(After::End);
    }
    let padding = rest.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
    rest[padding..].starts_with(b"\r\n").then_some(After::Part(end + padding + 2))
}

fn add_part(form: &mut Multipart, body: &[u8], start: usize, end: usize) -> Result<(), HttpError> {
    let blank = find(&body[start - 2..end + 2], b"\r\n\r\n")
        .ok_or_else(|| invalid("a part has no blank line after its headers"))?;
    let head = String::from_utf8_lossy(&body[start..(start - 2 + blank).max(start)]);
    let header = |wanted: &str| {
        head.split("\r\n")
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case(wanted))
            .map(|(_, value)| value.trim())
    };
    let (name, file_name) = header("content-disposition")
        .and_then(disposition)
        .ok_or_else(|| invalid("a part has no Content-Disposition: form-data with a name"))?;
    let content = &body[(start + blank + 2).min(end)..end];

    match file_name {
        None => form.fields.push((name, String::from_utf8_lossy(content).into_owned())),
        Some(file_name) if file_name.is_empty() && content.is_empty() => {}
        Some(file_name) => form.files.push(UploadedFile {
            field: name,
            file_name,
            content_type: header("content-type").unwrap_or("text/plain").to_owned(),
            bytes: content.to_vec(),
        }),
    }
    Ok(())
}

fn disposition(value: &str) -> Option<(String, Option<String>)> {
    let (kind, params) = value.split_once(';')?;
    if !kind.trim().eq_ignore_ascii_case("form-data") {
        return None;
    }
    let params = parameters(params)?;
    let param = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    Some((param("name")?.to_owned(), param("filename").map(base_name)))
}

fn parameters(text: &str) -> Option<Vec<(String, String)>> {
    let separators = [';', ' ', '\t'];
    let mut found = Vec::new();
    let mut rest = text.trim_start_matches(separators);
    while !rest.is_empty() {
        let (key, value) = rest.split_once('=').filter(|(key, _)| !key.contains(';'))?;
        let value = value.trim_start_matches([' ', '\t']);
        let (value, tail) = match value.strip_prefix('"') {
            Some(quoted) => unquote(quoted)?,
            None => {
                let end = value.find(';').unwrap_or(value.len());
                (value[..end].trim_end().to_owned(), &value[end..])
            }
        };
        let tail = tail.trim_start_matches([' ', '\t']);
        if !tail.is_empty() && !tail.starts_with(';') {
            return None;
        }
        found.push((key.trim().to_ascii_lowercase(), value));
        rest = tail.trim_start_matches(separators);
    }
    Some(found)
}

fn unquote(text: &str) -> Option<(String, &str)> {
    let mut value = String::new();
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((value, &text[i + 1..])),
            '\\' if text[i + 1..].starts_with(['"', '\\']) => value.push(chars.next()?.1),
            c => value.push(c),
        }
    }
    None
}

fn base_name(path: &str) -> String {
    match path.rsplit(['/', '\\']).next().unwrap_or_default() {
        "." | ".." => String::new(),
        name => name.to_owned(),
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let mut from = 0;
    while let Some(i) = haystack[from..].iter().position(|&b| b == first) {
        let at = from + i;
        if haystack[at + 1..].starts_with(rest) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

fn invalid(reason: &str) -> HttpError {
    HttpError::bad_request(format!("invalid multipart body: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYPE: &str = "multipart/form-data; boundary=----WebKitFormBoundaryX3b1";

    fn parsed(body: &str) -> Multipart {
        parse(Some(TYPE), body.as_bytes()).unwrap_or_else(|e| panic!("{}", e.message()))
    }

    fn rejected(content_type: &str, body: &str) -> (u16, String) {
        let error = parse(Some(content_type), body.as_bytes()).unwrap_err();
        (error.status(), error.message().to_owned())
    }

    fn file(field: &str, file_name: &str, content_type: &str, bytes: &[u8]) -> UploadedFile {
        let (field, file_name, content_type) = (field.to_owned(), file_name.to_owned(), content_type.to_owned());
        UploadedFile { field, file_name, content_type, bytes: bytes.to_vec() }
    }

    #[test]
    fn a_browser_form_gives_its_fields_and_files() {
        let form = parsed(
            "------WebKitFormBoundaryX3b1\r\n\
             Content-Disposition: form-data; name=\"title\"\r\n\
             \r\n\
             Holiday \u{1f334}\r\n\
             ------WebKitFormBoundaryX3b1\r\n\
             Content-Disposition: form-data; name=\"photos\"; filename=\"beach.png\"\r\n\
             Content-Type: image/png\r\n\
             \r\n\
             \u{89}PNG\r\n\r\nline\r\n\
             ------WebKitFormBoundaryX3b1\r\n\
             Content-Disposition: form-data; name=\"photos\"; filename=\"notes.txt\"\r\n\
             Content-Type: text/plain\r\n\
             \r\n\
             \r\n\
             ------WebKitFormBoundaryX3b1\r\n\
             Content-Disposition: form-data; name=\"avatar\"; filename=\"\"\r\n\
             Content-Type: application/octet-stream\r\n\
             \r\n\
             \r\n\
             ------WebKitFormBoundaryX3b1--\r\n",
        );
        assert_eq!(form.fields, [("title".to_owned(), "Holiday \u{1f334}".to_owned())]);
        assert_eq!(
            form.files,
            [
                file("photos", "beach.png", "image/png", "\u{89}PNG\r\n\r\nline".as_bytes()),
                file("photos", "notes.txt", "text/plain", b""),
            ]
        );
        assert_eq!((form.field("title"), form.field("photos")), (Some("Holiday \u{1f334}"), None));
        assert_eq!(form.file("photos").map(|f| f.file_name.as_str()), Some("beach.png"));
        assert_eq!(form.file("avatar"), None);
    }

    #[test]
    fn preamble_padding_epilogue_and_lookalike_boundaries() {
        let form = parse(
            Some("Multipart/Form-Data; charset=utf-8; boundary=\"b; 1\""),
            b"preamble\r\n--b; 1  \t\r\n\
              content-disposition: FORM-DATA; filename=data.bin; name=a\r\n\
              \r\n\
              x\r\n--b; 12\r\n--b; 1\r\n\
              Content-Disposition: form-data; name=\"empty\"\r\n\
              \r\n\
              --b; 1\r\n\
              Content-Disposition: form-data; name=\"q\\\"uote\"; filename=\"a;b.txt\"\r\n\
              \r\n\
              \r\n--b; 1--\r\nepilogue",
        )
        .unwrap();
        assert_eq!(form.fields, [("empty".to_owned(), String::new())]);
        assert_eq!(
            form.files,
            [file("a", "data.bin", "text/plain", b"x\r\n--b; 12"), file("q\"uote", "a;b.txt", "text/plain", b"")]
        );
    }

    #[test]
    fn a_file_name_keeps_only_its_last_part() {
        let names = ["../../etc/passwd", "C:\\Users\\ann\\cv.pdf", "dir/..", ".", "x\\\\y", "%22a%22"];
        let mut body = String::new();
        for name in names {
            body += "------WebKitFormBoundaryX3b1\r\n";
            body += &format!("Content-Disposition: form-data; name=f; filename=\"{name}\"\r\n\r\n.\r\n");
        }
        body += "------WebKitFormBoundaryX3b1--";
        let found: Vec<String> = parsed(&body).files.into_iter().map(|f| f.file_name).collect();
        assert_eq!(found, ["passwd", "cv.pdf", "", "", "y", "%22a%22"]);
    }

    #[test]
    fn an_empty_form_has_no_parts() {
        assert_eq!(parsed("------WebKitFormBoundaryX3b1--\r\n"), Multipart::default());
    }

    #[test]
    fn a_body_that_is_not_multipart_is_415() {
        for content_type in ["application/x-www-form-urlencoded", "multipart/mixed; boundary=x", ""] {
            let (status, message) = rejected(content_type, "--x--");
            assert_eq!(status, 415, "{content_type}");
            assert_eq!(message, "expected a multipart body with Content-Type: multipart/form-data");
        }
        assert_eq!(parse(None, b"--x--").unwrap_err().status(), 415);
    }

    #[test]
    fn a_malformed_body_is_400_with_the_reason() {
        let part = "Content-Disposition: form-data; name=\"a\"\r\n\r\nvalue";
        for (content_type, body, reason) in [
            ("multipart/form-data", "--x--", "Content-Type has no boundary"),
            ("multipart/form-data; boundary=", "----", "Content-Type has no boundary"),
            ("multipart/form-data; boundary=\"x", "--x--", "Content-Type has no boundary"),
            (TYPE, "no boundary here", "the body has no boundary line"),
            (TYPE, &format!("------WebKitFormBoundaryX3b1\r\n{part}"), "the body ends before the last boundary"),
            (
                TYPE,
                "------WebKitFormBoundaryX3b1\r\nContent-Type: text/plain\r\n\r\nx\r\n------WebKitFormBoundaryX3b1--",
                "a part has no Content-Disposition: form-data with a name",
            ),
            (
                TYPE,
                "------WebKitFormBoundaryX3b1\r\nContent-Disposition: attachment; name=a\r\n\r\nx\r\n\
                 ------WebKitFormBoundaryX3b1--",
                "a part has no Content-Disposition: form-data with a name",
            ),
            (
                TYPE,
                "------WebKitFormBoundaryX3b1\r\nContent-Disposition: form-data; name=\"a\r\n\r\nx\r\n\
                 ------WebKitFormBoundaryX3b1--",
                "a part has no Content-Disposition: form-data with a name",
            ),
            (
                TYPE,
                "------WebKitFormBoundaryX3b1\r\nContent-Disposition: form-data; name=a\r\n\
                 ------WebKitFormBoundaryX3b1--",
                "a part has no blank line after its headers",
            ),
        ] {
            let (status, message) = rejected(content_type, body);
            assert_eq!((status, message), (400, format!("invalid multipart body: {reason}")), "{body:?}");
        }
    }

    #[test]
    fn parameters_are_tokens_or_quoted_strings() {
        let found = parameters(" name=\"a \\\"b\\\" \\c\" ; FileName = x.txt ;").unwrap();
        let expected = [("name", "a \"b\" \\c"), ("filename", "x.txt")];
        assert_eq!(found, expected.map(|(key, value)| (key.to_owned(), value.to_owned())));
        assert_eq!(parameters("name=\"open"), None);
        assert_eq!(parameters("name=\"a\" x"), None);
        assert_eq!(parameters("flag; name=a"), None);
        assert_eq!(parameters(""), Some(Vec::new()));
    }
}
