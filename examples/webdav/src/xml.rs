pub(crate) struct Element {
    pub(crate) ns: String,
    pub(crate) name: String,
    pub(crate) parent: Option<usize>,
    pub(crate) text: String,
}

impl Element {
    pub(crate) fn is_dav(&self, name: &str) -> bool {
        self.ns == "DAV:" && self.name == name
    }
}

type Declared = Vec<(String, String)>;

pub(crate) fn parse(xml: &str) -> Vec<Element> {
    let mut elements: Vec<Element> = Vec::new();
    let mut open: Vec<(usize, Declared)> = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        let text = unescape(&rest[..start]);
        for (index, _) in &open {
            elements[*index].text.push_str(&text);
        }
        rest = &rest[start + 1..];
        let close = if rest.starts_with("!--") { "-->" } else { ">" };
        let Some(end) = rest.find(close) else { break };
        let tag = &rest[..end];
        rest = &rest[end + close.len()..];

        if tag.starts_with(['?', '!']) {
            continue;
        }
        if tag.starts_with('/') {
            open.pop();
            continue;
        }
        let (tag, closed) = tag.strip_suffix('/').map_or((tag, false), |tag| (tag, true));
        let (qname, attributes) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        let (prefix, name) = qname.split_once(':').unwrap_or(("", qname));
        let declared = declarations(attributes);
        let ns = declared
            .iter()
            .chain(open.iter().rev().flat_map(|(_, declared)| declared))
            .find(|(declared, _)| declared == prefix)
            .map(|(_, uri)| uri.clone())
            .unwrap_or_default();
        let parent = open.last().map(|(index, _)| *index);
        elements.push(Element { ns, name: name.to_owned(), parent, text: String::new() });
        if !closed {
            open.push((elements.len() - 1, declared));
        }
    }
    elements
}

fn declarations(mut rest: &str) -> Declared {
    let mut declared = Vec::new();
    while let Some((name, value)) = rest.split_once('=') {
        let value = value.trim_start();
        let Some(quote) = value.chars().next().filter(|quote| matches!(quote, '"' | '\'')) else { break };
        let Some((value, after)) = value[1..].split_once(quote) else { break };
        let name = name.trim();
        if name == "xmlns" {
            declared.push((String::new(), unescape(value)));
        } else if let Some(prefix) = name.strip_prefix("xmlns:") {
            declared.push((prefix.to_owned(), unescape(value)));
        }
        rest = after;
    }
    declared
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_get_the_namespace_of_their_prefix() {
        let xml = r#"<?xml version="1.0"?>
            <a:propfind xmlns:a="DAV:"><!-- <a:allprop/> --><a:prop xmlns="urn:paint" xmlns:b='urn:b'>
            <color/><a:getetag/><b:size></b:size></a:prop></a:propfind>"#;
        let names: Vec<_> = parse(xml).iter().map(|e| (e.ns.clone(), e.name.clone(), e.parent)).collect();
        let name = |ns: &str, name: &str, parent| (ns.to_owned(), name.to_owned(), parent);
        assert_eq!(
            names,
            [
                name("DAV:", "propfind", None),
                name("DAV:", "prop", Some(0)),
                name("urn:paint", "color", Some(1)),
                name("DAV:", "getetag", Some(1)),
                name("urn:b", "size", Some(1)),
            ]
        );
    }

    #[test]
    fn an_element_keeps_the_text_inside_it() {
        let xml = r#"<D:owner xmlns:D="DAV:"> <D:href>http://example.com/?a=1&amp;b=2</D:href> </D:owner>"#;
        let elements = parse(xml);
        assert_eq!(elements[0].text.trim(), "http://example.com/?a=1&b=2");
        assert_eq!(elements[1].text, "http://example.com/?a=1&b=2");
    }
}
