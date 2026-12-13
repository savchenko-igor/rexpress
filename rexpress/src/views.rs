use std::{
    collections::HashMap,
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{HttpError, http::push_html_escaped, json::Value};

pub trait ViewEngine: Send + Sync + 'static {
    fn render(&self, view: &str, data: Value) -> Result<String, HttpError>;
}

pub trait ViewData: sealed::Sealed {
    fn into_value(self) -> Result<Value, HttpError>;
}

impl ViewData for Value {
    fn into_value(self) -> Result<Value, HttpError> {
        Ok(self)
    }
}

#[cfg(feature = "serde")]
impl<T: serde::Serialize + ?Sized> ViewData for &T {
    fn into_value(self) -> Result<Value, HttpError> {
        Ok(crate::json::to_value(self)?)
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for crate::json::Value {}
    #[cfg(feature = "serde")]
    impl<T: serde::Serialize + ?Sized> Sealed for &T {}
}

pub(crate) struct Views {
    dir: PathBuf,
    pages: HashMap<String, Template>,
}

impl Views {
    pub(crate) fn load(dir: &Path) -> Self {
        let mut pages = HashMap::new();
        read_views(dir, dir, &mut pages)
            .unwrap_or_else(|e| panic!("set_views: cannot read {}: {e}", dir.display()));
        Self { dir: dir.to_owned(), pages }
    }
}

impl ViewEngine for Views {
    fn render(&self, view: &str, data: Value) -> Result<String, HttpError> {
        let name = view.strip_suffix(".html").unwrap_or(view);
        let Some(page) = self.pages.get(name) else {
            return Err(format!("no view {view:?} in {}", self.dir.display()).into());
        };
        page.render(&data).map_err(|e| format!("view {view:?}: {e}").into())
    }
}

fn read_views(root: &Path, dir: &Path, pages: &mut HashMap<String, Template>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            read_views(root, &path, pages)?;
        } else if path.extension().is_some_and(|ext| ext == "html") {
            let text = fs::read_to_string(&path)?;
            let page = Template::parse(&text).unwrap_or_else(|e| panic!("set_views: {}: {e}", path.display()));
            let name = path.strip_prefix(root).unwrap_or(&path).with_extension("");
            let parts: Vec<_> = name.components().map(|c| c.as_os_str().to_string_lossy()).collect();
            pages.insert(parts.join("/"), page);
        }
    }
    Ok(())
}

struct Template {
    parts: Vec<Part>,
    text_len: usize,
}

enum Part {
    Text(String),
    Value(String),
}

impl Template {
    fn parse(text: &str) -> Result<Self, String> {
        let line = |at: usize| text[..at].matches('\n').count() + 1;
        let mut parts = Vec::new();
        let mut text_len = 0;
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            let at = text.len() - rest.len() + start;
            let Some(end) = rest[start..].find("}}") else {
                return Err(format!("line {}: {{{{ without }}}}", line(at)));
            };
            let name = rest[start + 2..start + end].trim();
            if !is_name(name) {
                let tag = &rest[start..start + end + 2];
                return Err(format!("line {}: {tag} is not a name such as {{{{user.name}}}}", line(at)));
            }
            text_len += start;
            parts.push(Part::Text(rest[..start].to_owned()));
            parts.push(Part::Value(name.to_owned()));
            rest = &rest[start + end + 2..];
        }
        text_len += rest.len();
        parts.push(Part::Text(rest.to_owned()));
        parts.retain(|part| !matches!(part, Part::Text(text) if text.is_empty()));
        Ok(Self { parts, text_len })
    }

    fn render(&self, data: &Value) -> Result<String, String> {
        let mut out = String::with_capacity(self.text_len + self.text_len / 4);
        for part in &self.parts {
            match part {
                Part::Text(text) => out.push_str(text),
                Part::Value(name) => match name.split('.').try_fold(data, |value, key| value.get(key)) {
                    Some(Value::String(s)) => push_html_escaped(&mut out, s),
                    Some(Value::Null) => {}
                    Some(value @ (Value::Bool(_) | Value::Number(_))) => _ = write!(out, "{value}"),
                    Some(Value::Array(_)) => return Err(format!("{{{{{name}}}}} is a list, not text")),
                    Some(Value::Object(_)) => return Err(format!("{{{{{name}}}}} is an object, not text")),
                    None => return Err(format!("no value for {{{{{name}}}}}")),
                },
            }
        }
        Ok(out)
    }
}

fn is_name(name: &str) -> bool {
    name.split('.')
        .all(|key| !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-'))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn data(pairs: &[(&str, Value)]) -> Value {
        Value::Object(pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect::<BTreeMap<_, _>>())
    }

    fn render(text: &str, data: &Value) -> Result<String, String> {
        Template::parse(text)?.render(data)
    }

    #[test]
    fn values_are_escaped_and_found_by_path() {
        let user = data(&[("name", Value::String("<b>\"Ann\" & 'Bo'</b>".to_owned()))]);
        let page = data(&[("user", user), ("visits", Value::Number(3.0)), ("admin", Value::Bool(false))]);
        assert_eq!(
            render("<h1>{{ user.name }}</h1>{{visits}} {{admin}}", &page).unwrap(),
            "<h1>&lt;b&gt;&quot;Ann&quot; &amp; &#39;Bo&#39;&lt;/b&gt;</h1>3 false"
        );
    }

    #[test]
    fn null_is_empty_and_a_missing_value_or_a_list_is_an_error() {
        let page = data(&[("error", Value::Null), ("items", Value::Array(Vec::new()))]);
        assert_eq!(render("<p>{{error}}</p>", &page).unwrap(), "<p></p>");
        assert_eq!(render("{{nmae}}", &page).unwrap_err(), "no value for {{nmae}}");
        assert_eq!(render("{{error.text}}", &page).unwrap_err(), "no value for {{error.text}}");
        assert_eq!(render("{{items}}", &page).unwrap_err(), "{{items}} is a list, not text");
    }

    #[test]
    fn mistakes_are_found_with_their_line() {
        let error = |text: &str| Template::parse(text).err().unwrap();
        assert_eq!(error("<p>\n{{name</p>"), "line 2: {{ without }}");
        assert_eq!(error("a\nb\n{{user name}}"), "line 3: {{user name}} is not a name such as {{user.name}}");
        assert_eq!(error("{{{html}}}"), "line 1: {{{html}} is not a name such as {{user.name}}");
        assert_eq!(error("{{ }}"), "line 1: {{ }} is not a name such as {{user.name}}");
        assert_eq!(error("{{user.}}"), "line 1: {{user.}} is not a name such as {{user.name}}");
    }

    #[test]
    fn text_without_values_stays_as_it_is() {
        let text = "<p>a } b }} c { d</p>";
        assert_eq!(render(text, &Value::Null).unwrap(), text);
    }
}
