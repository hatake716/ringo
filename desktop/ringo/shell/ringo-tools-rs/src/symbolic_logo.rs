//! Native Rust replacement for `desktop/ringo/extensions/ringo-panel-button/symbolic-logo.py`.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::xml_dom::{parse_str, XmlElem, XmlNode};

const HUGE: i64 = 100_000;

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn extract_gradient_fill(style: &str) -> Option<(String, String)> {
    let needle = "fill:url(#";
    let start = style.find(needle)?;
    let rest = &style[start + needle.len()..];
    let end = rest.find(')')?;
    let grad = rest[..end].to_string();
    let full = format!("{needle}{grad})");
    Some((full, grad))
}

fn has_non_none_stroke(elem: &XmlElem) -> bool {
    if let Some(s) = elem.attr("stroke") {
        if !s.is_empty() && s != "none" {
            return true;
        }
    }
    if let Some(style) = elem.attr("style") {
        for part in style.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix("stroke:") {
                if val.trim() != "none" {
                    return true;
                }
            }
        }
    }
    false
}

fn validate_elem_recursive(elem: &XmlElem, src: &Path) -> Result<(), String> {
    let local = elem.local_name();
    if !matches!(local, "polyline" | "stop" | "linearGradient") {
        let style = elem.attr("style").unwrap_or("");
        let fill = elem.attr("fill").unwrap_or("");
        if style.contains("url(") || fill.contains("url(") {
            return Err(format!(
                "{}: <{}> に階調の塗りが残っている",
                src.display(),
                elem.tag
            ));
        }
    }
    if has_non_none_stroke(elem) {
        return Err(format!(
            "{}: <{}> に線 (stroke) がある",
            src.display(),
            elem.tag
        ));
    }
    for child in elem.child_elems() {
        validate_elem_recursive(child, src)?;
    }
    Ok(())
}

fn rewrite_paths(
    elem: &mut XmlElem,
    new_masks: &mut Vec<(String, String)>,
    seen_grads: &mut Vec<String>,
) -> usize {
    let mut count = 0;
    if elem.local_name() == "path" {
        if let Some(style) = elem.attr("style").map(|s| s.to_string()) {
            if let Some((full_match, grad)) = extract_gradient_fill(&style) {
                let mask_id = format!("nixos-fade-{grad}");
                if !seen_grads.contains(&grad) {
                    seen_grads.push(grad.clone());
                    new_masks.push((mask_id.clone(), grad));
                }
                elem.set_attr("style", style.replace(&full_match, "fill:#ffffff"));
                elem.set_attr("mask", format!("url(#{mask_id})"));
                count += 1;
            }
        }
    }
    for child in elem.child_elems_mut() {
        count += rewrite_paths(child, new_masks, seen_grads);
    }
    count
}

fn append_masks_to_defs(elem: &mut XmlElem, masks: &[(String, String)]) -> usize {
    let mut defs_count = 0;
    if elem.local_name() == "defs" {
        defs_count += 1;
        for (mask_id, grad) in masks {
            let mut fade = XmlElem::new(
                "polyline",
                vec![
                    (
                        "points".to_string(),
                        format!(
                            "{},{} {},{} {},{} {},{}",
                            -HUGE, -HUGE, HUGE, -HUGE, HUGE, HUGE, -HUGE, HUGE
                        ),
                    ),
                    ("style".to_string(), format!("fill:url(#{grad})")),
                ],
            );
            fade.children.clear();
            let mut mask = XmlElem::new(
                "mask",
                vec![
                    ("id".to_string(), mask_id.clone()),
                    ("style".to_string(), "mask-type:alpha".to_string()),
                    ("maskUnits".to_string(), "userSpaceOnUse".to_string()),
                    ("x".to_string(), (-HUGE).to_string()),
                    ("y".to_string(), (-HUGE).to_string()),
                    ("width".to_string(), (2 * HUGE).to_string()),
                    ("height".to_string(), (2 * HUGE).to_string()),
                ],
            );
            mask.children.push(XmlNode::Elem(fade));
            elem.children.push(XmlNode::Elem(mask));
        }
    }
    for child in elem.child_elems_mut() {
        defs_count += append_masks_to_defs(child, masks);
    }
    defs_count
}

pub fn convert_logo(src: &Path, dst: &Path) -> Result<(), String> {
    let text = fs::read_to_string(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let mut root = parse_str(&text)?;

    let mut new_masks = Vec::new();
    let mut seen_grads = Vec::new();
    let masked = rewrite_paths(&mut root, &mut new_masks, &mut seen_grads);
    if masked != 2 {
        return Err(format!(
            "{}: 階調で塗った path が 2 本でなく {masked} 本",
            src.display()
        ));
    }

    let defs_count = append_masks_to_defs(&mut root, &new_masks);
    if defs_count != 1 {
        return Err(format!(
            "{}: <defs> が 1 つでない ({defs_count})",
            src.display()
        ));
    }

    validate_elem_recursive(&root, src)?;
    let out = root.serialize(true, None);
    fs::write(dst, out).map_err(|e| format!("{}: {e}", dst.display()))?;
    Ok(())
}

fn st_wrap(path: &Path, fg: &str) -> Result<Vec<u8>, String> {
    let raw = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = std::str::from_utf8(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    let root = parse_str(text)?;
    let width = root.attr("width").unwrap_or("");
    let height = root.attr("height").unwrap_or("");
    let data = base64_encode(&raw);
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n\
<svg version=\"1.1\"\n\
     xmlns=\"http://www.w3.org/2000/svg\"\n\
     xmlns:xi=\"http://www.w3.org/2001/XInclude\"\n\
     width=\"{width}\"\n\
     height=\"{height}\">\n\
  <style type=\"text/css\">\n\
    rect,path,ellipse,circle,polygon {{\n\
      fill: {fg} !important;\n\
    }}\n\
    .warning {{\n\
      fill: #f5793e !important;\n\
    }}\n\
    .error {{\n\
      fill: #cc0000 !important;\n\
    }}\n\
    .success {{\n\
      fill: #4e9a06 !important;\n\
    }}\n\
  </style>\n\
  <g opacity=\"1\" ><xi:include href=\"data:text/xml;base64,{data}\"/></g>\n\
</svg>"
    )
    .into_bytes())
}

fn render_svg(svg: &[u8], size: u32) -> Result<Vec<u8>, String> {
    let mut child = Command::new("rsvg-convert")
        .args(["--width", &size.to_string(), "--height", &size.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn rsvg-convert: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(svg)
            .map_err(|e| format!("failed writing to rsvg-convert: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for rsvg-convert: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "rsvg-convert failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

pub fn check_logo(src: &Path, symbolic: &Path) -> Result<(), String> {
    let src_bytes = fs::read(src).map_err(|e| format!("{}: {e}", src.display()))?;
    for size in [19u32, 38u32] {
        let white = render_svg(&src_bytes, size)?;
        let wrapped_white = st_wrap(symbolic, "rgb(255,255,255)")?;
        if render_svg(&wrapped_white, size)? != white {
            return Err(format!(
                "{}: 文字色が白のとき {size}px で元のロゴと違う",
                symbolic.display()
            ));
        }
        let wrapped_black = st_wrap(symbolic, "rgb(0,0,0)")?;
        let dark_png = render_svg(&wrapped_black, size)?;
        let dark = image::load_from_memory(&dark_png)
            .map_err(|e| format!("decode dark png: {e}"))?
            .to_rgba8();
        let light = image::load_from_memory(&white)
            .map_err(|e| format!("decode white png: {e}"))?
            .to_rgba8();
        if dark.dimensions() != light.dimensions() {
            return Err(format!("{}: {size}px size mismatch", symbolic.display()));
        }
        for (dp, lp) in dark.pixels().zip(light.pixels()) {
            if dp[3] != lp[3] {
                return Err(format!(
                    "{}: 文字色が黒のとき {size}px で形が白のときと違う",
                    symbolic.display()
                ));
            }
            if dp[0] != 0 || dp[1] != 0 || dp[2] != 0 {
                return Err(format!(
                    "{}: 文字色が黒のとき {size}px で黒以外の色がある",
                    symbolic.display()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes_rfc4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn converts_two_gradient_paths_to_alpha_masks() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("logo.svg");
        let dst = td.path().join("logo-symbolic.svg");
        fs::write(
            &src,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
  <defs><linearGradient id="g1"/><linearGradient id="g2"/></defs>
  <path style="fill:url(#g1);stroke:none" d="M0 0"/>
  <path style="fill:url(#g2);stroke:none" d="M1 1"/>
</svg>"#,
        )
        .unwrap();
        convert_logo(&src, &dst).unwrap();
        let out = fs::read_to_string(&dst).unwrap();
        assert!(out.contains("nixos-fade-g1"));
        assert!(out.contains("nixos-fade-g2"));
        assert!(out.contains("mask-type:alpha"));
        assert!(out.contains("fill:#ffffff"));
    }
}
