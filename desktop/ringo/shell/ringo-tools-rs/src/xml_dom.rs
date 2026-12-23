//! Lightweight mutable XML DOM backed by `roxmltree` for parsing.
//!
//! Preserves original element/attribute namespace prefixes and local `xmlns:*`
//! declarations by inspecting each element's raw opening tag slice.

use roxmltree::{Document, Node};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlNode {
    Elem(XmlElem),
    Text(String),
    Comment(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlElem {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<XmlNode>,
}

impl XmlElem {
    pub fn new(tag: impl Into<String>, attrs: Vec<(String, String)>) -> Self {
        Self {
            tag: tag.into(),
            attrs,
            children: Vec::new(),
        }
    }

    pub fn local_name(&self) -> &str {
        self.tag.rsplit(':').next().unwrap_or(&self.tag)
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn set_attr(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        if let Some((_, v)) = self.attrs.iter_mut().find(|(k, _)| *k == name) {
            *v = value;
        } else {
            self.attrs.push((name, value));
        }
    }

    pub fn remove_attr(&mut self, name: &str) -> Option<String> {
        let idx = self.attrs.iter().position(|(k, _)| k == name)?;
        Some(self.attrs.remove(idx).1)
    }

    pub fn text_content(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            if let XmlNode::Text(t) = child {
                out.push_str(t);
            }
        }
        out
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.children.clear();
        self.children.push(XmlNode::Text(text.into()));
    }

    pub fn child_elems(&self) -> impl Iterator<Item = &XmlElem> {
        self.children.iter().filter_map(|c| match c {
            XmlNode::Elem(e) => Some(e),
            _ => None,
        })
    }

    pub fn child_elems_mut(&mut self) -> impl Iterator<Item = &mut XmlElem> {
        self.children.iter_mut().filter_map(|c| match c {
            XmlNode::Elem(e) => Some(e),
            _ => None,
        })
    }

    pub fn find_child(&self, tag: &str) -> Option<&XmlElem> {
        self.child_elems().find(|e| e.tag == tag)
    }

    pub fn find_child_mut(&mut self, tag: &str) -> Option<&mut XmlElem> {
        self.child_elems_mut().find(|e| e.tag == tag)
    }

    pub fn find_all_by_tag(&self, tag: &str) -> Vec<&XmlElem> {
        let mut out = Vec::new();
        self.collect_by_tag(tag, &mut out);
        out
    }

    fn collect_by_tag<'a>(&'a self, tag: &str, out: &mut Vec<&'a XmlElem>) {
        if self.tag == tag {
            out.push(self);
        }
        for child in self.child_elems() {
            child.collect_by_tag(tag, out);
        }
    }

    pub fn find_by_id(&self, id: &str) -> Option<&XmlElem> {
        if self.attr("id") == Some(id) {
            return Some(self);
        }
        for child in self.child_elems() {
            if let Some(found) = child.find_by_id(id) {
                return Some(found);
            }
        }
        None
    }

    pub fn find_by_id_mut(&mut self, id: &str) -> Option<&mut XmlElem> {
        if self.attr("id") == Some(id) {
            return Some(self);
        }
        for child in self.child_elems_mut() {
            if let Some(found) = child.find_by_id_mut(id) {
                return Some(found);
            }
        }
        None
    }

    pub fn serialize(&self, xml_decl: bool, indent: Option<usize>) -> String {
        let mut out = String::new();
        if xml_decl {
            out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        }
        self.write_to(&mut out, indent, 0);
        if indent.is_some() {
            out.push('\n');
        }
        out
    }

    fn write_to(&self, out: &mut String, indent: Option<usize>, depth: usize) {
        if let Some(step) = indent {
            for _ in 0..(depth * step) {
                out.push(' ');
            }
        }
        out.push('<');
        out.push_str(&self.tag);
        for (k, v) in &self.attrs {
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            push_escaped_attr(out, v);
            out.push('"');
        }
        if self.children.is_empty() {
            out.push_str(" />");
            return;
        }
        let has_elem_or_comment = self
            .children
            .iter()
            .any(|c| matches!(c, XmlNode::Elem(_) | XmlNode::Comment(_)));
        if indent.is_some() && has_elem_or_comment {
            out.push_str(">\n");
            let step = indent.unwrap();
            for child in &self.children {
                match child {
                    XmlNode::Elem(e) => {
                        e.write_to(out, indent, depth + 1);
                        out.push('\n');
                    }
                    XmlNode::Comment(c) => {
                        for _ in 0..((depth + 1) * step) {
                            out.push(' ');
                        }
                        out.push_str("<!--");
                        out.push_str(c);
                        out.push_str("-->\n");
                    }
                    XmlNode::Text(t) => {
                        if !t.trim().is_empty() {
                            for _ in 0..((depth + 1) * step) {
                                out.push(' ');
                            }
                            push_escaped_text(out, t.trim());
                            out.push('\n');
                        }
                    }
                }
            }
            for _ in 0..(depth * step) {
                out.push(' ');
            }
            out.push_str("</");
            out.push_str(&self.tag);
            out.push('>');
        } else {
            out.push('>');
            for child in &self.children {
                match child {
                    XmlNode::Elem(e) => e.write_to(out, None, depth + 1),
                    XmlNode::Text(t) => push_escaped_text(out, t),
                    XmlNode::Comment(c) => {
                        out.push_str("<!--");
                        out.push_str(c);
                        out.push_str("-->");
                    }
                }
            }
            out.push_str("</");
            out.push_str(&self.tag);
            out.push('>');
        }
    }
}

pub fn parse_str(input: &str) -> Result<XmlElem, String> {
    let doc = Document::parse(input).map_err(|e| format!("XML parse error: {e}"))?;
    Ok(convert_elem(doc.root_element(), input))
}

pub fn parse_fragment(input: &str) -> Result<XmlElem, String> {
    parse_str(input)
}

fn convert_elem(node: Node<'_, '_>, raw_input: &str) -> XmlElem {
    let raw_slice = &raw_input[node.range()];
    let (tag, attrs) = parse_open_tag(raw_slice, node.tag_name().name());
    let mut children = Vec::new();
    for child in node.children() {
        if child.is_element() {
            children.push(XmlNode::Elem(convert_elem(child, raw_input)));
        } else if child.is_text() {
            if let Some(t) = child.text() {
                children.push(XmlNode::Text(t.to_string()));
            }
        } else if child.is_comment() {
            if let Some(c) = child.text() {
                children.push(XmlNode::Comment(c.to_string()));
            }
        }
    }
    XmlElem {
        tag,
        attrs,
        children,
    }
}

/// Extract exact qualified tag name and attributes (including `xmlns*` and
/// prefixed attributes) directly from an element's raw start tag slice.
fn parse_open_tag(slice: &str, fallback_tag: &str) -> (String, Vec<(String, String)>) {
    let bytes = slice.as_bytes();
    if bytes.first() != Some(&b'<') {
        return (fallback_tag.to_string(), Vec::new());
    }
    let mut i = 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let tag_start = i;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/'
    {
        i += 1;
    }
    let tag = slice[tag_start..i].to_string();
    let mut attrs = Vec::new();

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = slice[name_start..i].to_string();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            break;
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val = decode_xml_entities(&slice[val_start..i]);
        if i < bytes.len() {
            i += 1;
        }
        attrs.push((name, val));
    }

    (tag, attrs)
}

fn decode_xml_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = s[i..].find(';') {
                let ent = &s[i + 1..i + semi];
                let decoded = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    i += semi + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn push_escaped_text(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn push_escaped_attr(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_preserves_prefixes_and_escapes() {
        let src = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
  <defs><linearGradient id="g1" xlink:href="#g0" /></defs>
  <text id="t">a &amp; b &lt; c</text>
</svg>"##;
        let mut root = parse_str(src).unwrap();
        assert_eq!(root.tag, "svg");
        assert_eq!(root.attr("xmlns:xlink"), Some("http://www.w3.org/1999/xlink"));
        let g1 = root.find_by_id("g1").unwrap();
        assert_eq!(g1.tag, "linearGradient");
        assert_eq!(g1.attr("xlink:href"), Some("#g0"));
        let t = root.find_by_id_mut("t").unwrap();
        assert_eq!(t.text_content(), "a & b < c");
        t.set_attr("data-note", "x\"y&z");
        let serialized = root.serialize(true, Some(2));
        let reparsed = parse_str(&serialized).unwrap();
        assert_eq!(
            reparsed.find_by_id("t").unwrap().attr("data-note"),
            Some("x\"y&z")
        );
        assert_eq!(
            reparsed.find_by_id("t").unwrap().text_content(),
            "a & b < c"
        );
    }
}
