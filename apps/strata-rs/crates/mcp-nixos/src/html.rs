//! Pure-Rust HTML entity decoder, tag stripper, mdBook/DocBook option parser, and NVF parser.

use regex::Regex;
use std::sync::OnceLock;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlOption {
    pub name: String,
    pub description: String,
    pub opt_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvfOption {
    pub name: String,
    pub opt_type: String,
    pub description: String,
    pub default: String,
    pub example: String,
    pub declarations: Vec<String>,
    pub url: String,
}

/// Decode common named and numeric HTML entities.
pub fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&i| i <= 16) {
            let entity = &after[..semi];
            if let Some(decoded) = resolve_entity(entity) {
                out.push_str(&decoded);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn resolve_entity(ent: &str) -> Option<String> {
    match ent {
        "amp" => Some("&".to_string()),
        "lt" => Some("<".to_string()),
        "gt" => Some(">".to_string()),
        "quot" => Some("\"".to_string()),
        "apos" | "#39" => Some("'".to_string()),
        "nbsp" => Some(" ".to_string()),
        "ndash" => Some("–".to_string()),
        "mdash" => Some("—".to_string()),
        "hellip" => Some("…".to_string()),
        "rarr" => Some("→".to_string()),
        "larr" => Some("←".to_string()),
        _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16)
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string()),
        _ if ent.starts_with('#') => ent[1..]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string()),
        _ => None,
    }
}

/// Strip HTML tags and normalize whitespace into single spaces.
pub fn strip_html(html: &str) -> String {
    if html.is_empty() {
        return String::new();
    }
    let mut buf = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                buf.push(' ');
            }
            '>' => {
                in_tag = false;
                buf.push(' ');
            }
            _ if !in_tag => buf.push(ch),
            _ => {}
        }
    }
    let decoded = decode_entities(&buf);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_html_preserve_lines(html: &str) -> String {
    let mut buf = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut tag_name = String::new();
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_name.clear();
            }
            '>' => {
                in_tag = false;
                let t = tag_name.trim().to_ascii_lowercase();
                if t == "br" || t == "br/" || t == "/p" || t == "/pre" || t == "/div" {
                    buf.push('\n');
                }
            }
            _ if in_tag => {
                if tag_name.len() < 16 {
                    tag_name.push(ch);
                }
            }
            _ => buf.push(ch),
        }
    }
    let decoded = decode_entities(&buf);
    decoded
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Parse Home Manager (mdBook `<h2 id="opt-...">`) or nix-darwin (DocBook `<dt>`/`<dd>`) HTML options.
pub fn parse_html_options_from_str(html: &str, source_url: &str) -> Vec<HtmlOption> {
    static H2_RE: OnceLock<Regex> = OnceLock::new();
    let h2_re = H2_RE.get_or_init(|| {
        Regex::new(r#"(?is)<h2\b[^>]*\bid\s*=\s*["']opt-[^"']*["'][^>]*>(.*?)</h2>"#).unwrap()
    });

    if h2_re.is_match(html) {
        return parse_mdbook_options(html, h2_re);
    }
    parse_docbook_options(html, source_url)
}

fn parse_mdbook_options(html: &str, h2_re: &Regex) -> Vec<HtmlOption> {
    static P_RE: OnceLock<Regex> = OnceLock::new();
    static EM_RE: OnceLock<Regex> = OnceLock::new();
    static NEXT_HEADING_RE: OnceLock<Regex> = OnceLock::new();
    let p_re = P_RE.get_or_init(|| Regex::new(r"(?is)<p\b[^>]*>(.*?)</p>").unwrap());
    let em_re = EM_RE.get_or_init(|| Regex::new(r"(?is)<em\b[^>]*>(.*?)</em>").unwrap());
    let next_h_re = NEXT_HEADING_RE.get_or_init(|| Regex::new(r"(?is)<h[12]\b").unwrap());

    let matches: Vec<_> = h2_re.captures_iter(html).collect();
    let mut out = Vec::with_capacity(matches.len());

    for (idx, cap) in matches.iter().enumerate() {
        let full = cap.get(0).unwrap();
        let inner = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let name = strip_html(inner);
        if name.is_empty() {
            continue;
        }

        let section_start = full.end();
        let section_end = matches
            .get(idx + 1)
            .map(|next| next.get(0).unwrap().start())
            .unwrap_or(html.len());
        let slice = &html[section_start..section_end];
        let bounded_slice = match next_h_re.find(slice) {
            Some(m) => &slice[..m.start()],
            None => slice,
        };

        let mut desc_parts = Vec::new();
        let mut type_info = String::new();
        let mut metadata_started = false;

        for pcap in p_re.captures_iter(bounded_slice) {
            let p_html = pcap.get(1).map(|m| m.as_str()).unwrap_or("");
            let label = em_re
                .captures(p_html)
                .and_then(|c| c.get(1))
                .map(|m| strip_html(m.as_str()))
                .unwrap_or_default();
            if label == "Type:" {
                metadata_started = true;
                let full_p = strip_html(p_html);
                type_info = full_p
                    .strip_prefix("Type:")
                    .unwrap_or(&full_p)
                    .trim()
                    .to_string();
            } else if matches!(label.as_str(), "Default:" | "Example:" | "Declared by:") {
                metadata_started = true;
            } else if !metadata_started {
                let text = strip_html(p_html);
                if !text.is_empty() {
                    desc_parts.push(text);
                }
            }
        }

        let description = truncate_chars(&desc_parts.join(" "), 200);
        out.push(HtmlOption {
            name,
            description,
            opt_type: type_info,
        });
    }
    out
}

fn parse_docbook_options(html: &str, source_url: &str) -> Vec<HtmlOption> {
    static DT_DD_RE: OnceLock<Regex> = OnceLock::new();
    static OPT_ID_RE: OnceLock<Regex> = OnceLock::new();
    static FIRST_P_RE: OnceLock<Regex> = OnceLock::new();
    let dt_dd_re = DT_DD_RE.get_or_init(|| {
        Regex::new(r"(?is)<dt\b[^>]*>(.*?)</dt>\s*<dd\b[^>]*>(.*?)</dd>").unwrap()
    });
    let opt_id_re =
        OPT_ID_RE.get_or_init(|| Regex::new(r#"(?is)\bid\s*=\s*["']opt-([^"']+)["']"#).unwrap());
    let first_p_re = FIRST_P_RE.get_or_init(|| Regex::new(r"(?is)<p\b[^>]*>(.*?)</p>").unwrap());

    let is_hm = source_url.contains("home-manager");
    let mut out = Vec::new();

    for cap in dt_dd_re.captures_iter(html) {
        let dt_html = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let dd_html = cap.get(2).map(|m| m.as_str()).unwrap_or("");

        let name = if is_hm {
            if let Some(id_cap) = opt_id_re.captures(dt_html) {
                id_cap[1].replace("_name_", "<name>")
            } else {
                strip_html(dt_html)
            }
        } else {
            strip_html(dt_html)
        };

        if name.is_empty() || (!name.contains('.') && name.split_whitespace().count() > 1) {
            continue;
        }

        let description = if let Some(pcap) = first_p_re.captures(dd_html) {
            strip_html(&pcap[1])
        } else {
            let full = strip_html_preserve_lines(dd_html);
            full.lines().next().unwrap_or("").trim().to_string()
        };

        let dd_lines = strip_html_preserve_lines(dd_html);
        let mut type_info = String::new();
        if let Some(idx) = dd_lines.find("Type:") {
            let after = &dd_lines[idx + "Type:".len()..];
            type_info = after.lines().next().unwrap_or("").trim().to_string();
        }

        out.push(HtmlOption {
            name,
            description: truncate_chars(&description, 200),
            opt_type: type_info,
        });
    }
    out
}

/// Parse NVF `options.html` (`vim.*` options).
pub fn parse_nvf_options_from_str(html: &str, base_url: &str) -> Vec<NvfOption> {
    static OPT_DIV_RE: OnceLock<Regex> = OnceLock::new();
    static ANCHOR_RE: OnceLock<Regex> = OnceLock::new();
    static HREF_RE: OnceLock<Regex> = OnceLock::new();
    static DECL_BLOCK_RE: OnceLock<Regex> = OnceLock::new();

    let opt_div_re = OPT_DIV_RE.get_or_init(|| {
        Regex::new(r#"(?is)<div\b[^>]*\bclass\s*=\s*["'](?:[^"']*\s)?option(?:\s+[^"']*)?["'][^>]*>"#).unwrap()
    });
    let anchor_re = ANCHOR_RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*class\s*=\s*["'][^"']*\boption-anchor\b[^"']*["'][^>]*>(.*?)</a>"#).unwrap()
    });
    let href_re = HREF_RE.get_or_init(|| Regex::new(r#"(?is)\bhref\s*=\s*["']([^"']+)["']"#).unwrap());
    let decl_re = DECL_BLOCK_RE.get_or_init(|| {
        Regex::new(r#"(?is)<div\b[^>]*class\s*=\s*["'][^"']*\boption-declared\b[^"']*["'][^>]*>(.*?)</div>"#).unwrap()
    });

    let base = Url::parse(base_url).ok();
    let starts: Vec<usize> = opt_div_re.find_iter(html).map(|m| m.start()).collect();
    let mut out = Vec::new();

    for (idx, &start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(html.len());
        let raw_block = &html[start..end];
        let Some(acap) = anchor_re.captures(raw_block) else {
            continue;
        };
        let anchor_tag = acap.get(0).map(|m| m.as_str()).unwrap_or("");
        let name = strip_html(acap.get(1).map(|m| m.as_str()).unwrap_or(""));
        if name != "vim" && !name.starts_with("vim.") {
            continue;
        }

        let option_url = href_re
            .captures(anchor_tag)
            .and_then(|c| c.get(1))
            .map(|m| resolve_url(base.as_ref(), base_url, m.as_str()))
            .unwrap_or_else(|| base_url.to_string());

        let mut declarations = Vec::new();
        if let Some(dcap) = decl_re.captures(raw_block) {
            let decl_inner = dcap.get(1).map(|m| m.as_str()).unwrap_or("");
            for hcap in href_re.captures_iter(decl_inner) {
                declarations.push(resolve_url(base.as_ref(), base_url, &hcap[1]));
            }
        }

        out.push(NvfOption {
            name,
            opt_type: extract_nvf_field(raw_block, "option-type", "Type:"),
            description: extract_nvf_field(raw_block, "option-description", ""),
            default: extract_nvf_field(raw_block, "option-default", "Default:"),
            example: extract_nvf_field(raw_block, "option-example", "Example:"),
            declarations,
            url: option_url,
        });
    }
    out
}

fn resolve_url(base: Option<&Url>, base_str: &str, href: &str) -> String {
    if let Some(b) = base
        && let Ok(joined) = b.join(href)
    {
        return joined.to_string();
    }
    format!("{base_str}{href}")
}

fn extract_nvf_field(block: &str, class_token: &str, label: &str) -> String {
    let marker = format!("class=\"{class_token}");
    let Some(start_idx) = block.find(&marker) else {
        return String::new();
    };
    let tail = &block[start_idx..];
    let Some(gt) = tail.find('>') else {
        return String::new();
    };
    let content_tail = &tail[gt + 1..];
    let inner = slice_until_matching_div(content_tail);
    let preserve = inner.contains("<pre");
    let mut text = if preserve {
        strip_html_preserve_lines(inner)
    } else {
        strip_html(inner)
    };
    if !label.is_empty()
        && let Some(stripped) = text.strip_prefix(label)
    {
        text = stripped.trim_start().to_string();
    }
    text
}

fn slice_until_matching_div(s: &str) -> &str {
    let mut depth = 1usize;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rest = &s[i..];
            if rest.starts_with("<div")
                && rest
                    .as_bytes()
                    .get(4)
                    .is_some_and(|b| matches!(b, b' ' | b'>' | b'\t' | b'\n' | b'\r'))
            {
                depth += 1;
                i += 4;
                continue;
            }
            if rest.starts_with("</div>") {
                depth -= 1;
                if depth == 0 {
                    return &s[..i];
                }
                i += 6;
                continue;
            }
        }
        i += 1;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_and_entities_work() {
        assert_eq!(
            strip_html("<p>Hello &amp; <code>world</code>&#33;</p>"),
            "Hello & world !"
        );
    }

    #[test]
    fn parses_mdbook_and_docbook_and_nvf_options() {
        let mdbook = r##"
            <h2 id="opt-programs.git.enable"><a class="header" href="#opt-programs.git.enable">programs.git.enable</a></h2>
            <p>Whether to enable Git.</p>
            <p><em>Type:</em> boolean</p>
            <p><em>Default:</em> false</p>
        "##;
        let opts = parse_html_options_from_str(mdbook, "https://example.invalid/print.html");
        assert_eq!(opts.len(), 1);
        assert_eq!(opts[0].name, "programs.git.enable");
        assert_eq!(opts[0].opt_type, "boolean");
        assert_eq!(opts[0].description, "Whether to enable Git.");

        let docbook = r#"
            <dl>
              <dt>services.nix-daemon.enable</dt>
              <dd><p>Enable nix-daemon service.</p><p><span class="term">Type: boolean</span></p></dd>
            </dl>
        "#;
        let dopts = parse_html_options_from_str(docbook, "https://example.invalid/darwin.html");
        assert_eq!(dopts.len(), 1);
        assert_eq!(dopts[0].name, "services.nix-daemon.enable");
        assert_eq!(dopts[0].opt_type, "boolean");

        let nvf = r##"
            <div class="options-container">
              <div class="option" id="opt-vim.viAlias">
                <div class="option-name"><a class="option-anchor" href="#opt-vim.viAlias">vim.viAlias</a></div>
                <div class="option-type">Type: boolean</div>
                <div class="option-description">Alias vi to nvim.</div>
                <div class="option-default">Default: false</div>
                <div class="option-declared"><a href="https://github.com/notashelf/nvf">nvf/vim.nix</a></div>
              </div>
            </div>
        "##;
        let nopts = parse_nvf_options_from_str(nvf, "https://nvf.notashelf.dev/options.html");
        assert_eq!(nopts.len(), 1);
        assert_eq!(nopts[0].name, "vim.viAlias");
        assert_eq!(nopts[0].opt_type, "boolean");
        assert_eq!(nopts[0].default, "false");
    }
}
