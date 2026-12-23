//! High-speed streaming AppStream XML parser for Flatpak repositories.
//!
//! Reads `~/.local/share/flatpak/appstream/<remote>/<arch>/active/appstream.xml`
//! and `/var/lib/flatpak/appstream/<remote>/<arch>/active/appstream.xml`
//! (with transparent `.xml.gz` fallback via `gzip -dc`) and builds the app
//! catalog in a single byte-oriented pass without third-party XML crates.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::{AppEntry, AppUrls, ReleaseNote, Screenshot, StoreCategory};

#[derive(Clone, Debug)]
pub struct AppStreamSource {
    pub remote: String,
    pub xml_path: PathBuf,
    pub is_gzipped: bool,
    pub icons_dir: PathBuf,
}

/// Discover all Flatpak AppStream XML catalogs on the host (user first, then system).
pub fn discover_appstream_sources() -> Vec<AppStreamSource> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(home).join(".local/share/flatpak/appstream"));
    }
    roots.push(PathBuf::from("/var/lib/flatpak/appstream"));

    let mut seen_remotes: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for root in roots {
        let Ok(remotes) = fs::read_dir(&root) else {
            continue;
        };
        let mut remote_entries: Vec<_> = remotes.flatten().collect();
        remote_entries.sort_by_key(|e| e.file_name());
        for r_entry in remote_entries {
            let remote = r_entry.file_name().to_string_lossy().into_owned();
            if seen_remotes.contains(&remote) {
                continue;
            }
            let r_path = r_entry.path();
            if !r_path.is_dir() {
                continue;
            }
            let Ok(arches) = fs::read_dir(&r_path) else {
                continue;
            };
            for a_entry in arches.flatten() {
                let active = a_entry.path().join("active");
                if !active.is_dir() {
                    continue;
                }
                let xml = active.join("appstream.xml");
                let gz = active.join("appstream.xml.gz");
                let icons_dir = active.join("icons");
                if xml.is_file() {
                    seen_remotes.insert(remote.clone());
                    out.push(AppStreamSource {
                        remote: remote.clone(),
                        xml_path: xml,
                        is_gzipped: false,
                        icons_dir,
                    });
                    break;
                } else if gz.is_file() {
                    seen_remotes.insert(remote.clone());
                    out.push(AppStreamSource {
                        remote: remote.clone(),
                        xml_path: gz,
                        is_gzipped: true,
                        icons_dir,
                    });
                    break;
                }
            }
        }
    }
    out
}

/// Load and merge desktop applications from all discovered Flatpak AppStream catalogs.
pub fn load_all_appstream_apps() -> Vec<AppEntry> {
    let sources = discover_appstream_sources();
    let mut apps = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for src in sources {
        let raw = if src.is_gzipped {
            match Command::new("gzip")
                .arg("-dc")
                .arg(&src.xml_path)
                .output()
            {
                Ok(out) if out.status.success() => out.stdout,
                _ => continue,
            }
        } else {
            match fs::read(&src.xml_path) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            }
        };

        let parsed = parse_appstream_bytes(&raw, &src.remote, &src.icons_dir);
        for app in parsed {
            if seen_ids.insert(app.id.clone()) {
                apps.push(app);
            }
        }
    }
    apps
}

/// Parse an AppStream XML document bytes into `AppEntry` items.
pub fn parse_appstream_bytes(bytes: &[u8], remote: &str, icons_dir: &Path) -> Vec<AppEntry> {
    let icon_index_128 = index_icon_dir(&icons_dir.join("128x128"));
    let icon_index_64 = index_icon_dir(&icons_dir.join("64x64"));

    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::with_capacity(2048);
    let mut pos = 0usize;
    let total = text.len();

    while let Some(rel) = text[pos..].find("<component") {
        let start = pos + rel;
        let after_name = start + "<component".len();
        let Some(&next_byte) = text.as_bytes().get(after_name) else {
            break;
        };
        if !matches!(next_byte, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
            pos = after_name;
            continue;
        }
        let Some(tag_end_rel) = text[after_name..].find('>') else {
            break;
        };
        let tag_end = after_name + tag_end_rel;
        let header = &text[start..=tag_end];
        let body_start = tag_end + 1;

        let Some(close_rel) = text[body_start..].find("</component>") else {
            break;
        };
        let body = &text[body_start..body_start + close_rel];
        pos = body_start + close_rel + "</component>".len();
        if pos > total {
            break;
        }

        let comp_type = attr_value(header, "type").unwrap_or("");
        if comp_type != "desktop-application" && comp_type != "desktop" {
            continue;
        }

        if let Some(entry) =
            parse_component(body, remote, icons_dir, &icon_index_128, &icon_index_64)
        {
            out.push(entry);
        }
    }

    out
}

fn index_icon_dir(dir: &Path) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Some(name) = e.file_name().to_str() {
                set.insert(name.to_string());
            }
        }
    }
    set
}

fn parse_component(
    body: &str,
    remote: &str,
    icons_dir: &Path,
    icon_128: &HashSet<String>,
    icon_64: &HashSet<String>,
) -> Option<AppEntry> {
    let raw_id = first_tag_text(body, "id")?.trim().to_string();
    let id = raw_id.strip_suffix(".desktop").unwrap_or(&raw_id).to_string();
    if id.is_empty() {
        return None;
    }

    let name = localized_tag_text(body, "name")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    let summary = localized_tag_text(body, "summary").unwrap_or_default();
    let description = localized_description(body);
    let license = first_tag_text(body, "project_license")
        .map(|s| decode_entities(s.trim()))
        .unwrap_or_default();
    let is_free_license = is_spdx_free_license(&license);

    let developer = parse_developer(body);
    let launchable_desktop_id = first_tag_text(body, "launchable").map(|s| s.trim().to_string());

    let (local_icon_path, remote_icon_url, stock_icon) =
        parse_icons(body, &id, icons_dir, icon_128, icon_64);

    let (brand_light, brand_dark) = parse_branding(body);
    let (verified, verification_website) = parse_custom_verification(body);
    let (bundle_ref, runtime) = parse_bundle(body, &id);
    let xdg_categories = parse_list_section(body, "categories", "category");
    let store_categories = StoreCategory::from_xdg_categories(&xdg_categories);
    let keywords = parse_keywords(body);
    let screenshots = parse_screenshots(body);
    let releases = parse_releases(body);
    let age_rating = parse_content_rating(body);
    let urls = parse_urls(body);

    Some(AppEntry {
        id,
        name,
        summary,
        description,
        developer,
        license,
        is_free_license,
        verified,
        verification_website,
        remote: remote.to_string(),
        bundle_ref,
        runtime,
        launchable_desktop_id,
        local_icon_path,
        remote_icon_url,
        stock_icon,
        brand_light,
        brand_dark,
        xdg_categories,
        store_categories,
        keywords,
        screenshots,
        releases,
        age_rating,
        urls,
    })
}

fn attr_value<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let mut search_from = 0usize;
    while let Some(idx) = tag[search_from..].find(key) {
        let abs = search_from + idx;
        let before_ok = abs == 0
            || matches!(
                tag.as_bytes()[abs - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'<'
            );
        let after = abs + key.len();
        if before_ok && tag[after..].starts_with('=') {
            let rest = &tag[after + 1..];
            let quote = rest.as_bytes().first().copied()?;
            if quote == b'"' || quote == b'\'' {
                let inner = &rest[1..];
                let end = inner.find(quote as char)?;
                return Some(&inner[..end]);
            }
        }
        search_from = after;
    }
    None
}

/// Extract text of the first `<tag ...>...</tag>` (non-nested).
fn first_tag_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find(&open_pat) {
        let start = pos + rel;
        let after_name = start + open_pat.len();
        let next_byte = xml.as_bytes().get(after_name).copied()?;
        if !matches!(next_byte, b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/') {
            pos = after_name;
            continue;
        }
        let gt = xml[after_name..].find('>')? + after_name;
        if xml.as_bytes().get(gt.saturating_sub(1)) == Some(&b'/') {
            pos = gt + 1;
            continue;
        }
        let content_start = gt + 1;
        let end = xml[content_start..].find(&close_pat)? + content_start;
        return Some(&xml[content_start..end]);
    }
    None
}

/// Choose Japanese (`xml:lang="ja"` / `"ja_JP"`) when available, otherwise default (no `xml:lang`),
/// otherwise `"en"`.
fn localized_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut pos = 0usize;
    let mut best_ja: Option<&str> = None;
    let mut best_default: Option<&str> = None;
    let mut best_en: Option<&str> = None;

    while let Some(rel) = xml[pos..].find(&open_pat) {
        let start = pos + rel;
        // Skip nested tags like `<developer><name>...</name></developer>` when scanning top-level `<name>`
        let after_name = start + open_pat.len();
        let Some(&next_byte) = xml.as_bytes().get(after_name) else {
            break;
        };
        if !matches!(next_byte, b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/') {
            pos = after_name;
            continue;
        }
        // If looking for `name`, ignore `<developer>...<name>` by checking we aren't inside `<developer`
        if tag == "name" {
            if let Some(dev_start) = xml[..start].rfind("<developer") {
                if !xml[dev_start..start].contains("</developer>") {
                    pos = after_name;
                    continue;
                }
            }
        }
        let Some(gt_rel) = xml[after_name..].find('>') else {
            break;
        };
        let gt = after_name + gt_rel;
        if xml.as_bytes().get(gt.saturating_sub(1)) == Some(&b'/') {
            pos = gt + 1;
            continue;
        }
        let header = &xml[start..=gt];
        let content_start = gt + 1;
        let Some(end_rel) = xml[content_start..].find(&close_pat) else {
            break;
        };
        let content = xml[content_start..content_start + end_rel].trim();
        pos = content_start + end_rel + close_pat.len();

        match attr_value(header, "xml:lang") {
            Some("ja") | Some("ja_JP") | Some("ja-JP") => {
                best_ja = Some(content);
                break;
            }
            None => {
                if best_default.is_none() {
                    best_default = Some(content);
                }
            }
            Some(l) if l == "en" || l.starts_with("en_") || l.starts_with("en-") => {
                if best_en.is_none() {
                    best_en = Some(content);
                }
            }
            _ => {}
        }
    }

    best_ja
        .or(best_default)
        .or(best_en)
        .map(|s| decode_entities(s))
}

fn localized_description(body: &str) -> String {
    // Only scan before `<releases>` so release `<description>` blocks aren't mistaken for app description.
    let scope = match body.find("<releases") {
        Some(idx) => &body[..idx],
        None => body,
    };
    let open_pat = "<description";
    let close_pat = "</description>";
    let mut pos = 0usize;
    let mut best_ja: Option<&str> = None;
    let mut best_default: Option<&str> = None;

    while let Some(rel) = scope[pos..].find(open_pat) {
        let start = pos + rel;
        let after = start + open_pat.len();
        let Some(&next) = scope.as_bytes().get(after) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
            pos = after;
            continue;
        }
        let Some(gt_rel) = scope[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let header = &scope[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = scope[c_start..].find(close_pat) else {
            break;
        };
        let inner = &scope[c_start..c_start + end_rel];
        pos = c_start + end_rel + close_pat.len();

        match attr_value(header, "xml:lang") {
            Some("ja") | Some("ja_JP") => {
                best_ja = Some(inner);
                break;
            }
            None => {
                if best_default.is_none() {
                    best_default = Some(inner);
                }
            }
            _ => {}
        }
    }

    best_ja
        .or(best_default)
        .map(format_appstream_markup)
        .unwrap_or_default()
}

/// Convert AppStream description markup (`<p>`, `<ul>`, `<li>`, `<code>`, `<em>`) to clean readable text.
pub fn format_appstream_markup(raw: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut text_buf = String::new();

    let flush_text = |text_buf: &mut String, out: &mut String| {
        if text_buf.is_empty() {
            return;
        }
        let decoded = decode_entities(text_buf);
        let collapsed = collapse_whitespace(&decoded);
        if !collapsed.is_empty() {
            out.push_str(&collapsed);
        }
        text_buf.clear();
    };

    for ch in raw.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let tag = tag_buf.trim().to_ascii_lowercase();
                let name = tag.split_whitespace().next().unwrap_or("");
                match name {
                    "p" => {
                        flush_text(&mut text_buf, &mut out);
                        if !out.is_empty() && !out.ends_with("\n\n") {
                            if out.ends_with('\n') {
                                out.push('\n');
                            } else {
                                out.push_str("\n\n");
                            }
                        }
                    }
                    "/p" => {
                        flush_text(&mut text_buf, &mut out);
                    }
                    "li" => {
                        flush_text(&mut text_buf, &mut out);
                        if !out.is_empty() && !out.ends_with('\n') {
                            out.push('\n');
                        }
                        out.push_str("• ");
                    }
                    "/li" => {
                        flush_text(&mut text_buf, &mut out);
                    }
                    "ul" | "ol" => {
                        flush_text(&mut text_buf, &mut out);
                        if !out.is_empty() && !out.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                    "/ul" | "/ol" => {
                        flush_text(&mut text_buf, &mut out);
                        if !out.ends_with("\n\n") {
                            out.push('\n');
                        }
                    }
                    _ => {}
                }
                tag_buf.clear();
            } else {
                tag_buf.push(ch);
            }
        } else if ch == '<' {
            flush_text(&mut text_buf, &mut out);
            in_tag = true;
            tag_buf.clear();
        } else {
            text_buf.push(ch);
        }
    }
    flush_text(&mut text_buf, &mut out);
    out.trim().to_string()
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn parse_developer(body: &str) -> String {
    if let Some(dev_block) = first_tag_text(body, "developer") {
        if let Some(n) = localized_tag_text_simple(dev_block, "name") {
            if !n.is_empty() {
                return n;
            }
        }
    }
    if let Some(n) = localized_tag_text_simple(body, "developer_name") {
        if !n.is_empty() {
            return n;
        }
    }
    String::new()
}

fn localized_tag_text_simple(xml: &str, tag: &str) -> Option<String> {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut pos = 0usize;
    let mut best_ja: Option<&str> = None;
    let mut best_default: Option<&str> = None;

    while let Some(rel) = xml[pos..].find(&open_pat) {
        let start = pos + rel;
        let after = start + open_pat.len();
        let Some(&next) = xml.as_bytes().get(after) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
            pos = after;
            continue;
        }
        let Some(gt_rel) = xml[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let header = &xml[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = xml[c_start..].find(&close_pat) else {
            break;
        };
        let content = xml[c_start..c_start + end_rel].trim();
        pos = c_start + end_rel + close_pat.len();
        match attr_value(header, "xml:lang") {
            Some("ja") | Some("ja_JP") => {
                best_ja = Some(content);
                break;
            }
            None if best_default.is_none() => best_default = Some(content),
            _ => {}
        }
    }
    best_ja.or(best_default).map(decode_entities)
}

fn parse_icons(
    body: &str,
    id: &str,
    icons_dir: &Path,
    icon_128: &HashSet<String>,
    icon_64: &HashSet<String>,
) -> (Option<PathBuf>, Option<String>, Option<String>) {
    let mut cached_name: Option<String> = None;
    let mut remote_url: Option<String> = None;
    let mut stock: Option<String> = None;

    let mut pos = 0usize;
    while let Some(rel) = body[pos..].find("<icon") {
        let start = pos + rel;
        let after = start + "<icon".len();
        let Some(&next) = body.as_bytes().get(after) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
            pos = after;
            continue;
        }
        let Some(gt_rel) = body[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let header = &body[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = body[c_start..].find("</icon>") else {
            break;
        };
        let val = body[c_start..c_start + end_rel].trim();
        pos = c_start + end_rel + "</icon>".len();

        match attr_value(header, "type") {
            Some("cached") => {
                let w = attr_value(header, "width")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0);
                if w >= 128 || cached_name.is_none() {
                    cached_name = Some(val.to_string());
                }
            }
            Some("remote") => {
                let w = attr_value(header, "width")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0);
                if w >= 128 || remote_url.is_none() {
                    remote_url = Some(val.to_string());
                }
            }
            Some("stock") => {
                if stock.is_none() {
                    stock = Some(val.to_string());
                }
            }
            _ => {}
        }
    }

    let candidate = cached_name.unwrap_or_else(|| format!("{id}.png"));
    let local_path = if icon_128.contains(&candidate) {
        Some(icons_dir.join("128x128").join(&candidate))
    } else if icon_64.contains(&candidate) {
        Some(icons_dir.join("64x64").join(&candidate))
    } else {
        None
    };

    (local_path, remote_url, stock)
}

fn parse_branding(body: &str) -> (Option<String>, Option<String>) {
    let Some(block) = first_tag_text(body, "branding") else {
        return (None, None);
    };
    let mut light = None;
    let mut dark = None;
    let mut pos = 0usize;
    while let Some(rel) = block[pos..].find("<color") {
        let start = pos + rel;
        let Some(gt_rel) = block[start..].find('>') else {
            break;
        };
        let gt = start + gt_rel;
        let header = &block[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = block[c_start..].find("</color>") else {
            break;
        };
        let hex = block[c_start..c_start + end_rel].trim().to_string();
        pos = c_start + end_rel + "</color>".len();

        if attr_value(header, "type") == Some("primary") && is_valid_hex_color(&hex) {
            match attr_value(header, "scheme_preference") {
                Some("light") => light = Some(hex),
                Some("dark") => dark = Some(hex),
                None => {
                    if light.is_none() {
                        light = Some(hex.clone());
                    }
                    if dark.is_none() {
                        dark = Some(hex);
                    }
                }
                _ => {}
            }
        }
    }
    (light, dark)
}

fn is_valid_hex_color(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('#') else {
        return false;
    };
    (rest.len() == 6 || rest.len() == 3) && rest.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_custom_verification(body: &str) -> (bool, Option<String>) {
    let Some(block) = first_tag_text(body, "custom") else {
        return (false, None);
    };
    let mut verified = false;
    let mut website = None;
    let mut login_name = None;
    let mut pos = 0usize;
    while let Some(rel) = block[pos..].find("<value") {
        let start = pos + rel;
        let Some(gt_rel) = block[start..].find('>') else {
            break;
        };
        let gt = start + gt_rel;
        let header = &block[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = block[c_start..].find("</value>") else {
            break;
        };
        let val = block[c_start..c_start + end_rel].trim();
        pos = c_start + end_rel + "</value>".len();

        match attr_value(header, "key") {
            Some("flathub::verification::verified") => verified = val == "true",
            Some("flathub::verification::website") if !val.is_empty() => {
                website = Some(val.to_string())
            }
            Some("flathub::verification::login_name") if !val.is_empty() => {
                login_name = Some(val.to_string())
            }
            _ => {}
        }
    }
    (verified, website.or(login_name))
}

fn parse_bundle(body: &str, id: &str) -> (String, String) {
    let mut pos = 0usize;
    while let Some(rel) = body[pos..].find("<bundle") {
        let start = pos + rel;
        let Some(gt_rel) = body[start..].find('>') else {
            break;
        };
        let gt = start + gt_rel;
        let header = &body[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = body[c_start..].find("</bundle>") else {
            break;
        };
        let val = body[c_start..c_start + end_rel].trim();
        pos = c_start + end_rel + "</bundle>".len();
        if attr_value(header, "type") == Some("flatpak") {
            let runtime = attr_value(header, "runtime").unwrap_or("").to_string();
            return (val.to_string(), runtime);
        }
    }
    (format!("app/{id}/x86_64/stable"), String::new())
}

fn parse_list_section(body: &str, section: &str, item_tag: &str) -> Vec<String> {
    let Some(block) = first_tag_text(body, section) else {
        return Vec::new();
    };
    let open = format!("<{item_tag}");
    let close = format!("</{item_tag}>");
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = block[pos..].find(&open) {
        let start = pos + rel;
        let Some(gt_rel) = block[start..].find('>') else {
            break;
        };
        let c_start = start + gt_rel + 1;
        let Some(end_rel) = block[c_start..].find(&close) else {
            break;
        };
        let val = decode_entities(block[c_start..c_start + end_rel].trim());
        pos = c_start + end_rel + close.len();
        if !val.is_empty() && !out.contains(&val) {
            out.push(val);
        }
    }
    out
}

fn parse_keywords(body: &str) -> Vec<String> {
    let Some(block) = first_tag_text(body, "keywords") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = block[pos..].find("<keyword") {
        let start = pos + rel;
        let after = start + "<keyword".len();
        let Some(&next) = block.as_bytes().get(after) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
            pos = after;
            continue;
        }
        let Some(gt_rel) = block[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let header = &block[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = block[c_start..].find("</keyword>") else {
            break;
        };
        let val = decode_entities(block[c_start..c_start + end_rel].trim());
        pos = c_start + end_rel + "</keyword>".len();

        let lang = attr_value(header, "xml:lang");
        if matches!(lang, None | Some("ja") | Some("ja_JP") | Some("en"))
            && !val.is_empty()
            && !out.contains(&val)
        {
            out.push(val);
        }
        if out.len() >= 24 {
            break;
        }
    }
    out
}

fn parse_screenshots(body: &str) -> Vec<Screenshot> {
    let Some(block) = first_tag_text(body, "screenshots") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = block[pos..].find("<screenshot") {
        let start = pos + rel;
        let after = start + "<screenshot".len();
        let Some(&next) = block.as_bytes().get(after) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
            pos = after;
            continue;
        }
        let Some(gt_rel) = block[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let header = &block[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = block[c_start..].find("</screenshot>") else {
            break;
        };
        let inner = &block[c_start..c_start + end_rel];
        pos = c_start + end_rel + "</screenshot>".len();

        let is_default = attr_value(header, "type") == Some("default");
        let caption = localized_tag_text_simple(inner, "caption").filter(|s| !s.is_empty());

        let mut best_thumb: Option<(u32, u32, String)> = None;
        let mut best_full: Option<(u32, u32, String)> = None;
        let mut ipos = 0usize;
        while let Some(irel) = inner[ipos..].find("<image") {
            let istart = ipos + irel;
            let Some(igt_rel) = inner[istart..].find('>') else {
                break;
            };
            let igt = istart + igt_rel;
            let iheader = &inner[istart..=igt];
            let ic_start = igt + 1;
            let Some(iend_rel) = inner[ic_start..].find("</image>") else {
                break;
            };
            let url = inner[ic_start..ic_start + iend_rel].trim().to_string();
            ipos = ic_start + iend_rel + "</image>".len();
            if !url.starts_with("http://") && !url.starts_with("https://") {
                continue;
            }
            let w = attr_value(iheader, "width")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let h = attr_value(iheader, "height")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let kind = attr_value(iheader, "type").unwrap_or("source");

            if kind == "source" {
                if best_full.as_ref().map(|b| w > b.0).unwrap_or(true) {
                    best_full = Some((w, h, url.clone()));
                }
            }
            // Prefer ~752px-1248px thumbnail for crisp HiDPI cards without downloading giant 4K PNGs
            let score = if (600..=1300).contains(&w) {
                10000 + w
            } else if w > 0 {
                w
            } else {
                500
            };
            let best_score = best_thumb
                .as_ref()
                .map(|b| {
                    if (600..=1300).contains(&b.0) {
                        10000 + b.0
                    } else if b.0 > 0 {
                        b.0
                    } else {
                        500
                    }
                })
                .unwrap_or(0);
            if best_thumb.is_none() || score > best_score {
                best_thumb = Some((w, h, url));
            }
        }

        if let Some((tw, th, thumb_url)) = best_thumb {
            let (fw, fh, full_url) = best_full.unwrap_or((tw, th, thumb_url.clone()));
            out.push(Screenshot {
                thumb_url,
                full_url,
                caption,
                is_default,
                width: if tw > 0 { tw } else { fw },
                height: if th > 0 { th } else { fh },
            });
        }
        if out.len() >= 8 {
            break;
        }
    }
    out
}

fn parse_releases(body: &str) -> Vec<ReleaseNote> {
    let Some(block) = first_tag_text(body, "releases") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = block[pos..].find("<release") {
        let start = pos + rel;
        let after = start + "<release".len();
        let Some(&next) = block.as_bytes().get(after) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/') {
            pos = after;
            continue;
        }
        let Some(gt_rel) = block[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let header = &block[start..=gt];
        let self_closing = block.as_bytes().get(gt.saturating_sub(1)) == Some(&b'/');

        let version = attr_value(header, "version").unwrap_or("").to_string();
        let timestamp = attr_value(header, "timestamp")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        let desc = if self_closing {
            pos = gt + 1;
            String::new()
        } else {
            let c_start = gt + 1;
            if let Some(end_rel) = block[c_start..].find("</release>") {
                let inner = &block[c_start..c_start + end_rel];
                pos = c_start + end_rel + "</release>".len();
                first_tag_text(inner, "description")
                    .map(format_appstream_markup)
                    .unwrap_or_default()
            } else {
                pos = c_start;
                String::new()
            }
        };

        if !version.is_empty() {
            out.push(ReleaseNote {
                version,
                timestamp,
                description: desc,
            });
        }
        if out.len() >= 5 {
            break;
        }
    }
    out
}

fn parse_content_rating(body: &str) -> u8 {
    let Some(block) = first_tag_text(body, "content_rating") else {
        return 4;
    };
    let mut age = 4u8;
    let mut pos = 0usize;
    while let Some(rel) = block[pos..].find("<content_attribute") {
        let start = pos + rel;
        let Some(gt_rel) = block[start..].find('>') else {
            break;
        };
        let gt = start + gt_rel;
        let header = &block[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = block[c_start..].find("</content_attribute>") else {
            break;
        };
        let level = block[c_start..c_start + end_rel].trim();
        pos = c_start + end_rel + "</content_attribute>".len();

        let attr_id = attr_value(header, "id").unwrap_or("");
        let bump = match (attr_id, level) {
            (_, "none") => 0,
            ("violence-bloodshed" | "violence-realistic" | "sex-nudity" | "sex-themes", "intense") => 18,
            ("drugs-narcotics" | "money-gambling", "intense") => 18,
            ("violence-bloodshed" | "violence-realistic" | "drugs-alcohol" | "drugs-tobacco", "moderate") => 15,
            ("language-profanity" | "social-chat" | "social-info", "intense") => 15,
            ("violence-cartoon" | "violence-fantasy" | "language-profanity" | "social-chat", "moderate") => 12,
            (_, "intense") => 15,
            (_, "moderate") => 12,
            _ => 4,
        };
        age = age.max(bump);
    }
    age
}

fn parse_urls(body: &str) -> AppUrls {
    let mut urls = AppUrls::default();
    let mut pos = 0usize;
    while let Some(rel) = body[pos..].find("<url") {
        let start = pos + rel;
        let after = start + "<url".len();
        let Some(&next) = body.as_bytes().get(after) else {
            break;
        };
        if !matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
            pos = after;
            continue;
        }
        let Some(gt_rel) = body[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let header = &body[start..=gt];
        let c_start = gt + 1;
        let Some(end_rel) = body[c_start..].find("</url>") else {
            break;
        };
        let val = decode_entities(body[c_start..c_start + end_rel].trim());
        pos = c_start + end_rel + "</url>".len();

        if !val.starts_with("http://") && !val.starts_with("https://") {
            continue;
        }
        match attr_value(header, "type") {
            Some("homepage") => urls.homepage = Some(val),
            Some("bugtracker") => urls.bugtracker = Some(val),
            Some("help") => urls.help = Some(val),
            Some("donation") => urls.donation = Some(val),
            Some("vcs-browser") => urls.vcs_browser = Some(val),
            _ => {}
        }
    }
    urls
}

fn is_spdx_free_license(license: &str) -> bool {
    let upper = license.to_ascii_uppercase();
    if upper.is_empty() || upper.contains("PROPRIETARY") {
        return false;
    }
    [
        "GPL", "LGPL", "AGPL", "MIT", "APACHE", "BSD", "MPL", "ISC", "CC0", "UNLICENSE",
        "ZLIB", "BSL", "EUPL", "CDDL", "EPL", "ARTISTIC", "WTFPL", "0BSD",
    ]
    .iter()
    .any(|kw| upper.contains(kw))
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch == '&' {
            if let Some(semi) = s[i + 1..].find(';') {
                let entity = &s[i + 1..i + 1 + semi];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    e if e.starts_with("#x") || e.starts_with("#X") => {
                        u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
                    }
                    e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
                    _ => None,
                };
                if let Some(c) = decoded {
                    out.push(c);
                    let target = i + 1 + semi;
                    while let Some(&(j, _)) = chars.peek() {
                        chars.next();
                        if j >= target {
                            break;
                        }
                    }
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out
}

/// Rank-search apps across Japanese & English names, IDs, keywords, summaries, and descriptions.
pub fn search_apps<'a>(apps: &'a [AppEntry], query: &str) -> Vec<&'a AppEntry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    let mut scored: Vec<(i32, &'a AppEntry)> = Vec::new();

    for app in apps {
        let name_l = app.name.to_lowercase();
        let id_l = app.id.to_lowercase();
        let sum_l = app.summary.to_lowercase();
        let dev_l = app.developer.to_lowercase();

        let mut score = 0i32;
        let mut all_match = true;
        for tok in &tokens {
            let mut tok_score = 0i32;
            if name_l == *tok {
                tok_score = 120;
            } else if name_l.starts_with(tok) {
                tok_score = 90;
            } else if name_l.contains(tok) {
                tok_score = 70;
            } else if id_l.ends_with(tok) || id_l.contains(tok) {
                tok_score = 55;
            } else if app.keywords.iter().any(|k| k.to_lowercase().contains(tok)) {
                tok_score = 45;
            } else if sum_l.contains(tok) {
                tok_score = 35;
            } else if dev_l.contains(tok) {
                tok_score = 25;
            } else if app.description.to_lowercase().contains(tok) {
                tok_score = 10;
            }

            if tok_score == 0 {
                all_match = false;
                break;
            }
            score += tok_score;
        }

        if all_match {
            if app.verified {
                score += 8;
            }
            if app.has_visual_richness() {
                score += 4;
            }
            scored.push((score, app));
        }
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
    });
    scored.into_iter().map(|(_, a)| a).collect()
}

pub fn build_id_index(apps: &[AppEntry]) -> HashMap<String, usize> {
    apps.iter()
        .enumerate()
        .map(|(i, a)| (a.id.clone(), i))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<components version="0.8" origin="flatpak">
  <component type="desktop-application">
    <id>org.example.Studio</id>
    <name>Example Studio</name>
    <name xml:lang="ja">サンプルスタジオ</name>
    <summary>Creative editor</summary>
    <summary xml:lang="ja">クリエイティブ制作アプリ</summary>
    <project_license>GPL-3.0-or-later</project_license>
    <description>
      <p>English intro.</p>
    </description>
    <description xml:lang="ja">
      <p>日本語の説明 &amp; ガイド。</p>
      <ul>
        <li>高速描画</li>
        <li>ダークモード対応</li>
      </ul>
    </description>
    <developer id="org.example">
      <name>Example Team</name>
    </developer>
    <branding>
      <color type="primary" scheme_preference="light">#BFDBFE</color>
      <color type="primary" scheme_preference="dark">#1E3A8A</color>
    </branding>
    <custom>
      <value key="flathub::verification::verified">true</value>
      <value key="flathub::verification::website">example.org</value>
    </custom>
    <categories>
      <category>Graphics</category>
      <category>Video</category>
    </categories>
    <keywords>
      <keyword>design</keyword>
      <keyword xml:lang="ja">画像編集</keyword>
    </keywords>
    <screenshots>
      <screenshot type="default">
        <caption xml:lang="ja">メイン画面</caption>
        <image type="source" width="1920" height="1080">https://example.org/orig.png</image>
        <image type="thumbnail" width="752" height="423">https://example.org/thumb.png</image>
      </screenshot>
    </screenshots>
    <releases>
      <release version="2.4.0" timestamp="1760000000">
        <description><p>Bug fixes &amp; speed.</p></description>
      </release>
    </releases>
    <content_rating type="oars-1.1">
      <content_attribute id="violence-fantasy">moderate</content_attribute>
    </content_rating>
    <url type="homepage">https://example.org</url>
    <bundle type="flatpak" runtime="org.gnome.Platform/x86_64/48">app/org.example.Studio/x86_64/stable</bundle>
  </component>
  <component type="runtime">
    <id>org.gnome.Platform</id>
    <name>Platform</name>
  </component>
</components>"#;

    #[test]
    fn parses_localized_appstream_component() {
        let apps = parse_appstream_bytes(SAMPLE_XML.as_bytes(), "flathub", Path::new("/nonexistent"));
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        assert_eq!(app.id, "org.example.Studio");
        assert_eq!(app.name, "サンプルスタジオ");
        assert_eq!(app.summary, "クリエイティブ制作アプリ");
        assert!(app.description.contains("日本語の説明 & ガイド。"));
        assert!(app.description.contains("• 高速描画"));
        assert_eq!(app.developer, "Example Team");
        assert!(app.verified);
        assert_eq!(app.verification_website.as_deref(), Some("example.org"));
        assert_eq!(app.brand_light.as_deref(), Some("#BFDBFE"));
        assert_eq!(app.brand_dark.as_deref(), Some("#1E3A8A"));
        assert_eq!(app.age_rating, 12);
        assert_eq!(app.latest_version(), Some("2.4.0"));
        assert_eq!(app.screenshots.len(), 1);
        assert_eq!(app.screenshots[0].thumb_url, "https://example.org/thumb.png");
        assert_eq!(app.screenshots[0].full_url, "https://example.org/orig.png");
        assert_eq!(app.screenshots[0].caption.as_deref(), Some("メイン画面"));
        assert!(app.store_categories.contains(&StoreCategory::Create));
        assert!(app.is_free_license);
    }

    #[test]
    fn search_ranks_name_above_description() {
        let apps = parse_appstream_bytes(SAMPLE_XML.as_bytes(), "flathub", Path::new("/nonexistent"));
        let res = search_apps(&apps, "サンプル");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "org.example.Studio");
        let kw = search_apps(&apps, "画像編集");
        assert_eq!(kw.len(), 1);
    }
}
