//! Owned XML DOM built on `roxmltree` with namespace, comment, PI,
//! canonicalization, and pretty-indentation support for libvirt domain XML.

use roxmltree::{Document, Node, NodeType};
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlNode {
    Element(XmlElement),
    Text(String),
    Comment(String),
    PI {
        target: String,
        value: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlElement {
    pub prefix: Option<String>,
    pub name: String,
    pub xmlns: Vec<(Option<String>, String)>,
    pub attrs: Vec<(Option<String>, String, String)>,
    pub children: Vec<XmlNode>,
}

impl XmlElement {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            prefix: None,
            name: name.into(),
            xmlns: Vec::new(),
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn parse(xml: &str) -> Result<Self, String> {
        let doc = Document::parse(xml).map_err(|e| format!("XML 解析エラー: {e}"))?;
        let root = doc.root_element();
        Ok(Self::from_roxml(root, &[]))
    }

    fn from_roxml(node: Node<'_, '_>, parent_ns: &[(Option<String>, String)]) -> Self {
        let all_ns: Vec<(Option<String>, String)> = node
            .namespaces()
            .map(|ns| (ns.name().map(str::to_string), ns.uri().to_string()))
            .collect();

        let declared_ns: Vec<(Option<String>, String)> = all_ns
            .iter()
            .filter(|pair| !parent_ns.contains(pair))
            .cloned()
            .collect();

        let tag = node.tag_name();
        let prefix = match tag.namespace() {
            Some(uri) => {
                if node.default_namespace() == Some(uri) {
                    None
                } else {
                    node.lookup_prefix(uri).map(str::to_string)
                }
            }
            None => None,
        };

        let attrs: Vec<(Option<String>, String, String)> = node
            .attributes()
            .map(|attr| {
                let qname = &node.document().input_text()[attr.range_qname()];
                let aprefix = qname.split_once(':').map(|(prefix, _)| prefix.to_owned());
                (aprefix, attr.name().to_string(), attr.value().to_string())
            })
            .collect();

        let mut children = Vec::new();
        for child in node.children() {
            match child.node_type() {
                NodeType::Element => {
                    children.push(XmlNode::Element(Self::from_roxml(child, &all_ns)));
                }
                NodeType::Text => {
                    if let Some(t) = child.text() {
                        children.push(XmlNode::Text(t.to_string()));
                    }
                }
                NodeType::Comment => {
                    if let Some(c) = child.text() {
                        children.push(XmlNode::Comment(c.to_string()));
                    }
                }
                NodeType::PI => {
                    if let Some(pi) = child.pi() {
                        children.push(XmlNode::PI {
                            target: pi.target.to_string(),
                            value: pi.value.map(str::to_string),
                        });
                    }
                }
                NodeType::Root => {}
            }
        }

        Self {
            prefix,
            name: tag.name().to_string(),
            xmlns: declared_ns,
            attrs,
            children,
        }
    }

    pub fn with_attr(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.set_attr(key, val);
        self
    }

    pub fn with_text(mut self, val: impl Into<String>) -> Self {
        self.set_text(val);
        self
    }

    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(p, k, _)| p.is_none() && k == key)
            .map(|(_, _, v)| v.as_str())
    }

    pub fn attr_map(&self) -> BTreeMap<&str, &str> {
        let mut map = BTreeMap::new();
        for (p, k, v) in &self.attrs {
            if p.is_none() {
                map.insert(k.as_str(), v.as_str());
            }
        }
        map
    }

    pub fn set_attr(&mut self, key: impl Into<String>, val: impl Into<String>) {
        let key = key.into();
        let val = val.into();
        if let Some((_, _, existing)) = self
            .attrs
            .iter_mut()
            .find(|(p, k, _)| p.is_none() && *k == key)
        {
            *existing = val;
        } else {
            self.attrs.push((None, key, val));
        }
    }

    pub fn remove_attr(&mut self, key: &str) {
        self.attrs.retain(|(p, k, _)| !(p.is_none() && k == key));
    }

    pub fn direct_text(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            if let XmlNode::Text(t) = child {
                out.push_str(t);
            }
        }
        out
    }

    pub fn trimmed_text(&self) -> String {
        self.direct_text().trim().to_string()
    }

    pub fn set_text(&mut self, val: impl Into<String>) {
        self.children.retain(|c| !matches!(c, XmlNode::Text(_)));
        self.children.insert(0, XmlNode::Text(val.into()));
    }

    pub fn child_elements(&self) -> impl Iterator<Item = &XmlElement> {
        self.children.iter().filter_map(|c| match c {
            XmlNode::Element(el) => Some(el),
            _ => None,
        })
    }

    pub fn child_elements_mut(&mut self) -> impl Iterator<Item = &mut XmlElement> {
        self.children.iter_mut().filter_map(|c| match c {
            XmlNode::Element(el) => Some(el),
            _ => None,
        })
    }

    pub fn find_child(&self, name: &str) -> Option<&XmlElement> {
        self.child_elements().find(|el| el.name == name)
    }

    pub fn find_child_mut(&mut self, name: &str) -> Option<&mut XmlElement> {
        self.child_elements_mut().find(|el| el.name == name)
    }

    pub fn find_children(&self, name: &str) -> Vec<&XmlElement> {
        self.child_elements().filter(|el| el.name == name).collect()
    }

    pub fn child_text(&self, name: &str) -> Option<String> {
        self.find_child(name).map(|el| el.direct_text())
    }

    pub fn ensure_child(&mut self, name: &str) -> &mut XmlElement {
        let pos = self
            .children
            .iter()
            .position(|c| matches!(c, XmlNode::Element(el) if el.name == name));
        let idx = match pos {
            Some(i) => i,
            None => {
                self.children.push(XmlNode::Element(XmlElement::new(name)));
                self.children.len() - 1
            }
        };
        match &mut self.children[idx] {
            XmlNode::Element(el) => el,
            _ => unreachable!(),
        }
    }

    pub fn push_child(&mut self, el: XmlElement) -> &mut XmlElement {
        self.children.push(XmlNode::Element(el));
        let idx = self.children.len() - 1;
        match &mut self.children[idx] {
            XmlNode::Element(el) => el,
            _ => unreachable!(),
        }
    }

    pub fn remove_children_named(&mut self, names: &[&str]) {
        self.children
            .retain(|c| !matches!(c, XmlNode::Element(el) if names.contains(&el.name.as_str())));
    }

    pub fn retain_children(&mut self, mut keep: impl FnMut(&XmlElement) -> bool) {
        self.children.retain(|c| match c {
            XmlNode::Element(el) => keep(el),
            _ => true,
        });
    }

    pub fn descendants(&self) -> Vec<&XmlElement> {
        let mut out = Vec::new();
        fn walk<'a>(el: &'a XmlElement, out: &mut Vec<&'a XmlElement>) {
            out.push(el);
            for child in el.child_elements() {
                walk(child, out);
            }
        }
        walk(self, &mut out);
        out
    }

    pub fn strip_whitespace_nodes(&mut self) {
        self.children.retain(|c| match c {
            XmlNode::Text(t) => !t.trim().is_empty(),
            _ => true,
        });
        for child in self.child_elements_mut() {
            child.strip_whitespace_nodes();
        }
    }

    /// Indent element-only domain XML while preserving mixed content and metadata.
    pub fn indent(&mut self, space: &str) {
        self.indent_inner(space, 0);
    }

    fn indent_inner(&mut self, space: &str, level: usize) {
        let has_non_text = self.children.iter().any(|c| !matches!(c, XmlNode::Text(_)));
        // Metadata may contain application-specific mixed content, including significant spaces.
        let preserve_space = self.attrs.iter().any(|(prefix, key, value)| {
            prefix.as_deref() == Some("xml") && key == "space" && value == "preserve"
        });
        if !has_non_text
            || self.name == "metadata"
            || preserve_space
            || self
                .children
                .iter()
                .any(|c| matches!(c, XmlNode::Text(text) if !text.trim().is_empty()))
        {
            return;
        }
        let child_indent = format!("\n{}", space.repeat(level + 1));
        let close_indent = format!("\n{}", space.repeat(level));

        self.children.retain(|n| !matches!(n, XmlNode::Text(_)));
        let old = std::mem::take(&mut self.children);
        for mut node in old {
            if let XmlNode::Element(ref mut el) = node {
                el.indent_inner(space, level + 1);
            }
            self.children.push(XmlNode::Text(child_indent.clone()));
            self.children.push(node);
        }
        self.children.push(XmlNode::Text(close_indent));
    }

    /// Structural comparison equivalent to comparing `(tag, attrs, trimmed_text, [children])`.
    pub fn structural_eq(&self, other: &XmlElement) -> bool {
        if self.prefix != other.prefix || self.name != other.name {
            return false;
        }
        let mut a1: Vec<_> = self.attrs.iter().collect();
        let mut a2: Vec<_> = other.attrs.iter().collect();
        a1.sort();
        a2.sort();
        if a1 != a2 {
            return false;
        }
        if self.trimmed_text() != other.trimmed_text() {
            return false;
        }
        let c1: Vec<_> = self.child_elements().collect();
        let c2: Vec<_> = other.child_elements().collect();
        if c1.len() != c2.len() {
            return false;
        }
        c1.iter().zip(c2.iter()).all(|(x, y)| x.structural_eq(y))
    }

    /// Compact canonical form for element equivalence (sorted attrs, stripped whitespace text).
    pub fn canonical_compact(&self) -> String {
        let mut clone = self.clone();
        clone.strip_whitespace_nodes();
        clone.sort_attrs_recursively();
        clone.to_xml_string(false)
    }

    fn sort_attrs_recursively(&mut self) {
        self.attrs
            .sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        self.xmlns.sort();
        for child in self.child_elements_mut() {
            child.sort_attrs_recursively();
        }
    }

    pub fn to_xml_string(&self, xml_declaration: bool) -> String {
        let mut out = String::new();
        if xml_declaration {
            out.push_str("<?xml version='1.0' encoding='utf-8'?>\n");
        }
        self.write_xml(&mut out);
        out
    }

    fn write_xml(&self, out: &mut String) {
        out.push('<');
        if let Some(p) = &self.prefix {
            let _ = write!(out, "{p}:{}", self.name);
        } else {
            out.push_str(&self.name);
        }
        for (prefix, uri) in &self.xmlns {
            match prefix {
                Some(p) => {
                    let _ = write!(out, " xmlns:{p}=\"");
                    push_escaped_attr(out, uri);
                    out.push('"');
                }
                None => {
                    out.push_str(" xmlns=\"");
                    push_escaped_attr(out, uri);
                    out.push('"');
                }
            }
        }
        for (prefix, key, val) in &self.attrs {
            out.push(' ');
            if let Some(p) = prefix {
                let _ = write!(out, "{p}:{key}");
            } else {
                out.push_str(key);
            }
            out.push_str("=\"");
            push_escaped_attr(out, val);
            out.push('"');
        }
        if self.children.is_empty() {
            out.push_str(" />");
            return;
        }
        out.push('>');
        for child in &self.children {
            match child {
                XmlNode::Element(el) => el.write_xml(out),
                XmlNode::Text(t) => push_escaped_text(out, t),
                XmlNode::Comment(c) => {
                    let _ = write!(out, "<!--{c}-->");
                }
                XmlNode::PI { target, value } => match value {
                    Some(v) => {
                        let _ = write!(out, "<?{target} {v}?>");
                    }
                    None => {
                        let _ = write!(out, "<?{target}?>");
                    }
                },
            }
        }
        out.push_str("</");
        if let Some(p) = &self.prefix {
            let _ = write!(out, "{p}:{}", self.name);
        } else {
            out.push_str(&self.name);
        }
        out.push('>');
    }
}

fn push_escaped_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn push_escaped_attr(out: &mut String, val: &str) {
    for ch in val.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_qualified_attributes_and_mixed_content_survive_formatting() {
        let input = r#"<domain><metadata><item xmlns="urn:test" xmlns:t="urn:test" t:id="a">before <em>value</em> after</item></metadata><description> </description></domain>"#;
        let mut domain = XmlElement::parse(input).unwrap();
        domain.indent("  ");
        let rendered = domain.to_xml_string(false);
        let doc = Document::parse(&rendered).unwrap();
        let item = doc
            .descendants()
            .find(|n| n.has_tag_name(("urn:test", "item")))
            .unwrap();
        assert_eq!(item.attribute(("urn:test", "id")), Some("a"));
        assert_eq!(item.first_child().unwrap().text(), Some("before "));
        assert_eq!(item.last_child().unwrap().text(), Some(" after"));
        assert_eq!(
            doc.descendants()
                .find(|n| n.has_tag_name("description"))
                .unwrap()
                .text(),
            Some(" ")
        );
    }

    #[test]
    fn preserves_libosinfo_namespace_and_structural_equality() {
        let xml = r#"<?xml version='1.0' encoding='utf-8'?>
<domain xmlns:ns0="http://libosinfo.org/xmlns/libvirt/domain/1.0" type="kvm">
  <name>win11</name>
  <metadata>
    <ns0:libosinfo>
      <ns0:os id="http://microsoft.com/win/11" />
    </ns0:libosinfo>
  </metadata>
  <!-- comment kept -->
  <devices />
</domain>"#;

        let mut dom = XmlElement::parse(xml).unwrap();
        let serialized = dom.to_xml_string(true);
        assert!(serialized.contains(r#"xmlns:ns0="http://libosinfo.org/xmlns/libvirt/domain/1.0""#));
        assert!(serialized.contains("<ns0:libosinfo>"));
        assert!(serialized.contains("<ns0:os id=\"http://microsoft.com/win/11\""));
        assert!(serialized.contains("<!-- comment kept -->"));

        let reparsed = XmlElement::parse(&serialized).unwrap();
        assert!(dom.structural_eq(&reparsed));

        dom.indent("  ");
        let reparsed_indented = XmlElement::parse(&dom.to_xml_string(true)).unwrap();
        assert!(reparsed.structural_eq(&reparsed_indented));
    }
}
