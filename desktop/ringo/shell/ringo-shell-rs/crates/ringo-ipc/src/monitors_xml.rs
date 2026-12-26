//! Parser and serializer for GNOME `~/.config/monitors.xml` (`<monitors version="2">`).
//!
//! Handles connector normalization between DRM (`HDMI-A-1`, `DP-2`) and GNOME (`HDMI-1`, `DP-2`)
//! plus EDID vendor/product/serial fallback so monitor layouts survive GPU/connector renumbering.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorTransform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl MonitorTransform {
    pub fn from_xml(rotation: &str, flipped: bool) -> Self {
        match (rotation.trim().to_ascii_lowercase().as_str(), flipped) {
            ("left" | "90", false) => Self::Rotate90,
            ("upside_down" | "180", false) => Self::Rotate180,
            ("right" | "270", false) => Self::Rotate270,
            ("normal" | "0" | "", true) => Self::Flipped,
            ("left" | "90", true) => Self::Flipped90,
            ("upside_down" | "180", true) => Self::Flipped180,
            ("right" | "270", true) => Self::Flipped270,
            _ => Self::Normal,
        }
    }

    pub fn to_xml(self) -> (&'static str, bool) {
        match self {
            Self::Normal => ("normal", false),
            Self::Rotate90 => ("left", false),
            Self::Rotate180 => ("upside_down", false),
            Self::Rotate270 => ("right", false),
            Self::Flipped => ("normal", true),
            Self::Flipped90 => ("left", true),
            Self::Flipped180 => ("upside_down", true),
            Self::Flipped270 => ("right", true),
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90 | Self::Rotate270 | Self::Flipped90 | Self::Flipped270
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorSpec {
    pub connector: String,
    pub vendor: String,
    pub product: String,
    pub serial: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorModeSpec {
    pub width: i32,
    pub height: i32,
    pub rate: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogicalMonitorConfig {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub primary: bool,
    pub transform: MonitorTransform,
    pub monitors: Vec<(MonitorSpec, MonitorModeSpec)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorConfig {
    pub layout_mode: String,
    pub logical_monitors: Vec<LogicalMonitorConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedMonitorInfo {
    pub connector: String,
    pub vendor: String,
    pub product: String,
    pub serial: String,
}

/// Normalizes DRM and GNOME connector names to a canonical comparable key.
/// Example: `HDMI-A-1` -> `HDMI-1`, `HDMI-A-2` -> `HDMI-2`, `DP-2` -> `DP-2`.
pub fn normalize_connector_name(name: &str) -> String {
    let trimmed = name.trim();
    if let Some(rest) = trimmed.strip_prefix("HDMI-A-") {
        format!("HDMI-{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("HDMI-B-") {
        format!("HDMI-{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("DisplayPort-") {
        format!("DP-{rest}")
    } else {
        trimmed.to_string()
    }
}

fn extract_tag_content<'a>(xml: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let open = format!("<{tag}>");
    let open_attr = format!("<{tag} ");
    let close = format!("</{tag}>");
    let start_pos = if let Some(i) = xml.find(&open) {
        (i, i + open.len())
    } else if let Some(i) = xml.find(&open_attr) {
        let gt = xml[i..].find('>')?;
        (i, i + gt + 1)
    } else {
        return None;
    };
    let rest = &xml[start_pos.1..];
    let end_rel = rest.find(&close)?;
    let _ = start_pos.0;
    Some((&rest[..end_rel], &rest[end_rel + close.len()..]))
}

fn extract_all_blocks<'a>(mut xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    while let Some((body, tail)) = extract_tag_content(xml, tag) {
        out.push(body);
        xml = tail;
    }
    out
}

fn unescape_xml(s: &str) -> String {
    s.trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Parses a GNOME `monitors.xml` v2 document into a list of saved configurations.
pub fn parse_monitors_xml(xml: &str) -> Result<Vec<MonitorConfig>, String> {
    let mut configs = Vec::new();
    for cfg_body in extract_all_blocks(xml, "configuration") {
        let layout_mode = extract_tag_content(cfg_body, "layoutmode")
            .map(|(v, _)| unescape_xml(v))
            .unwrap_or_else(|| "logical".to_string());

        let mut logical_monitors = Vec::new();
        for lm_body in extract_all_blocks(cfg_body, "logicalmonitor") {
            let x = extract_tag_content(lm_body, "x")
                .and_then(|(v, _)| v.trim().parse::<i32>().ok())
                .unwrap_or(0);
            let y = extract_tag_content(lm_body, "y")
                .and_then(|(v, _)| v.trim().parse::<i32>().ok())
                .unwrap_or(0);
            let scale = extract_tag_content(lm_body, "scale")
                .and_then(|(v, _)| v.trim().parse::<f64>().ok())
                .filter(|s| s.is_finite() && *s > 0.0)
                .unwrap_or(1.0);
            let primary = extract_tag_content(lm_body, "primary")
                .map(|(v, _)| matches!(v.trim().to_ascii_lowercase().as_str(), "yes" | "true" | "1"))
                .unwrap_or(false);

            let transform = if let Some((t_body, _)) = extract_tag_content(lm_body, "transform") {
                let rot = extract_tag_content(t_body, "rotation")
                    .map(|(v, _)| v.trim())
                    .unwrap_or("normal");
                let flipped = extract_tag_content(t_body, "flipped")
                    .map(|(v, _)| matches!(v.trim().to_ascii_lowercase().as_str(), "yes" | "true" | "1"))
                    .unwrap_or(false);
                MonitorTransform::from_xml(rot, flipped)
            } else {
                MonitorTransform::Normal
            };

            let mut monitors = Vec::new();
            for m_body in extract_all_blocks(lm_body, "monitor") {
                let Some((spec_body, _)) = extract_tag_content(m_body, "monitorspec") else {
                    continue;
                };
                let connector = extract_tag_content(spec_body, "connector")
                    .map(|(v, _)| unescape_xml(v))
                    .unwrap_or_default();
                let vendor = extract_tag_content(spec_body, "vendor")
                    .map(|(v, _)| unescape_xml(v))
                    .unwrap_or_default();
                let product = extract_tag_content(spec_body, "product")
                    .map(|(v, _)| unescape_xml(v))
                    .unwrap_or_default();
                let serial = extract_tag_content(spec_body, "serial")
                    .map(|(v, _)| unescape_xml(v))
                    .unwrap_or_default();

                let mode = if let Some((mode_body, _)) = extract_tag_content(m_body, "mode") {
                    let width = extract_tag_content(mode_body, "width")
                        .and_then(|(v, _)| v.trim().parse::<i32>().ok())
                        .unwrap_or(1920);
                    let height = extract_tag_content(mode_body, "height")
                        .and_then(|(v, _)| v.trim().parse::<i32>().ok())
                        .unwrap_or(1080);
                    let rate = extract_tag_content(mode_body, "rate")
                        .and_then(|(v, _)| v.trim().parse::<f64>().ok())
                        .unwrap_or(60.0);
                    MonitorModeSpec {
                        width,
                        height,
                        rate,
                    }
                } else {
                    MonitorModeSpec {
                        width: 1920,
                        height: 1080,
                        rate: 60.0,
                    }
                };

                monitors.push((
                    MonitorSpec {
                        connector,
                        vendor,
                        product,
                        serial,
                    },
                    mode,
                ));
            }

            if !monitors.is_empty() {
                logical_monitors.push(LogicalMonitorConfig {
                    x,
                    y,
                    scale,
                    primary,
                    transform,
                    monitors,
                });
            }
        }

        if !logical_monitors.is_empty() {
            configs.push(MonitorConfig {
                layout_mode,
                logical_monitors,
            });
        }
    }
    Ok(configs)
}

/// Serializes configurations back to GNOME `monitors.xml` v2 format.
pub fn serialize_monitors_xml(configs: &[MonitorConfig]) -> String {
    let mut out = String::from("<monitors version=\"2\">\n");
    for cfg in configs {
        out.push_str("  <configuration>\n");
        let _ = writeln!(out, "    <layoutmode>{}</layoutmode>", escape_xml(&cfg.layout_mode));
        for lm in &cfg.logical_monitors {
            out.push_str("    <logicalmonitor>\n");
            let _ = writeln!(out, "      <x>{}</x>", lm.x);
            let _ = writeln!(out, "      <y>{}</y>", lm.y);
            let _ = writeln!(out, "      <scale>{}</scale>", lm.scale);
            if lm.primary {
                out.push_str("      <primary>yes</primary>\n");
            }
            if lm.transform != MonitorTransform::Normal {
                let (rot, flipped) = lm.transform.to_xml();
                out.push_str("      <transform>\n");
                let _ = writeln!(out, "        <rotation>{rot}</rotation>");
                let _ = writeln!(
                    out,
                    "        <flipped>{}</flipped>",
                    if flipped { "yes" } else { "no" }
                );
                out.push_str("      </transform>\n");
            }
            for (spec, mode) in &lm.monitors {
                out.push_str("      <monitor>\n");
                out.push_str("        <monitorspec>\n");
                let _ = writeln!(out, "          <connector>{}</connector>", escape_xml(&spec.connector));
                let _ = writeln!(out, "          <vendor>{}</vendor>", escape_xml(&spec.vendor));
                let _ = writeln!(out, "          <product>{}</product>", escape_xml(&spec.product));
                let _ = writeln!(out, "          <serial>{}</serial>", escape_xml(&spec.serial));
                out.push_str("        </monitorspec>\n");
                out.push_str("        <mode>\n");
                let _ = writeln!(out, "          <width>{}</width>", mode.width);
                let _ = writeln!(out, "          <height>{}</height>", mode.height);
                let _ = writeln!(out, "          <rate>{:.3}</rate>", mode.rate);
                out.push_str("        </mode>\n");
                out.push_str("      </monitor>\n");
            }
            out.push_str("    </logicalmonitor>\n");
        }
        out.push_str("  </configuration>\n");
    }
    out.push_str("</monitors>\n");
    out
}

/// Matches the best saved `MonitorConfig` for the currently connected monitors.
/// Prefers exact normalized connector + EDID match, then EDID-only fallback (surviving GPU swaps).
pub fn match_monitors_config<'a>(
    configs: &'a [MonitorConfig],
    connected: &[ConnectedMonitorInfo],
) -> Option<&'a MonitorConfig> {
    if connected.is_empty() {
        return None;
    }

    // Pass 1: exact normalized connector + vendor/product/serial match.
    for cfg in configs {
        let specs: Vec<&MonitorSpec> = cfg
            .logical_monitors
            .iter()
            .flat_map(|lm| lm.monitors.iter().map(|(s, _)| s))
            .collect();
        if specs.len() != connected.len() {
            continue;
        }
        let mut used = HashSet::new();
        let all_match = specs.iter().all(|s| {
            let s_conn = normalize_connector_name(&s.connector);
            connected.iter().enumerate().any(|(idx, c)| {
                !used.contains(&idx)
                    && normalize_connector_name(&c.connector) == s_conn
                    && (s.vendor.is_empty() || c.vendor == s.vendor)
                    && (s.product.is_empty() || c.product == s.product)
                    && (s.serial.is_empty() || c.serial == s.serial)
                    && {
                        used.insert(idx);
                        true
                    }
            })
        });
        if all_match {
            return Some(cfg);
        }
    }

    // Pass 2: EDID-only fallback (survives DP-2 <-> DP-5 / HDMI-A-1 <-> HDMI-A-2 changes).
    for cfg in configs {
        let specs: Vec<&MonitorSpec> = cfg
            .logical_monitors
            .iter()
            .flat_map(|lm| lm.monitors.iter().map(|(s, _)| s))
            .collect();
        if specs.len() != connected.len() {
            continue;
        }
        let mut used = HashSet::new();
        let all_match = specs.iter().all(|s| {
            if s.vendor.is_empty() && s.product.is_empty() {
                return false;
            }
            connected.iter().enumerate().any(|(idx, c)| {
                !used.contains(&idx)
                    && c.vendor == s.vendor
                    && c.product == s.product
                    && c.serial == s.serial
                    && {
                        used.insert(idx);
                        true
                    }
            })
        });
        if all_match {
            return Some(cfg);
        }
    }

    None
}

/// Resolves the path to `monitors.xml`:
/// `RINGO_MONITORS_XML_PATH` (if non-empty) -> `$XDG_CONFIG_HOME/monitors.xml` -> `$HOME/.config/monitors.xml`.
pub fn monitors_xml_path() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("RINGO_MONITORS_XML_PATH").filter(|v| !v.is_empty())
    {
        return Some(PathBuf::from(override_path));
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("monitors.xml"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".config/monitors.xml"))
}

fn specs_match_1to1(a: &[&MonitorSpec], b: &[&MonitorSpec]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut used = HashSet::new();
    a.iter().all(|sa| {
        let sa_conn = normalize_connector_name(&sa.connector);
        b.iter().enumerate().any(|(idx, sb)| {
            !used.contains(&idx)
                && normalize_connector_name(&sb.connector) == sa_conn
                && (sa.vendor.is_empty() || sb.vendor.is_empty() || sa.vendor == sb.vendor)
                && (sa.product.is_empty() || sb.product.is_empty() || sa.product == sb.product)
                && (sa.serial.is_empty() || sb.serial.is_empty() || sa.serial == sb.serial)
                && {
                    used.insert(idx);
                    true
                }
        })
    })
}

/// Inserts `new_cfg` at the front while removing any existing entry whose monitor set
/// matches `new_cfg` 1-to-1 by normalized connector name and EDID, preserving other setups.
pub fn upsert_monitors_config(
    existing: &[MonitorConfig],
    new_cfg: MonitorConfig,
) -> Vec<MonitorConfig> {
    let new_specs: Vec<&MonitorSpec> = new_cfg
        .logical_monitors
        .iter()
        .flat_map(|lm| lm.monitors.iter().map(|(s, _)| s))
        .collect();

    let mut out = Vec::with_capacity(existing.len() + 1);
    out.push(new_cfg.clone());
    for cfg in existing {
        let cfg_specs: Vec<&MonitorSpec> = cfg
            .logical_monitors
            .iter()
            .flat_map(|lm| lm.monitors.iter().map(|(s, _)| s))
            .collect();
        if !specs_match_1to1(&cfg_specs, &new_specs) {
            out.push(cfg.clone());
        }
    }
    out
}

/// Atomically writes `configs` to `path` via a sibling temporary file and `rename`.
pub fn save_monitors_xml(path: &Path, configs: &[MonitorConfig]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    let xml = serialize_monitors_xml(configs);
    let tmp_path = parent.join(format!(".monitors.xml.tmp.{}", std::process::id()));
    std::fs::write(&tmp_path, xml.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", tmp_path.display()))?;
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to rename {} to {}: {err}", tmp_path.display(), path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MONITORS_XML: &str = r#"<monitors version="2">
  <configuration>
    <layoutmode>logical</layoutmode>
    <logicalmonitor>
      <x>1080</x>
      <y>0</y>
      <scale>1</scale>
      <primary>yes</primary>
      <monitor>
        <monitorspec>
          <connector>DP-5</connector>
          <vendor>ACR</vendor>
          <product>VG271 P</product>
          <serial>0x85208c88</serial>
        </monitorspec>
        <mode>
          <width>1920</width>
          <height>1080</height>
          <rate>143.855</rate>
        </mode>
      </monitor>
    </logicalmonitor>
    <logicalmonitor>
      <x>0</x>
      <y>0</y>
      <scale>1</scale>
      <transform>
        <rotation>left</rotation>
        <flipped>no</flipped>
      </transform>
      <monitor>
        <monitorspec>
          <connector>HDMI-1</connector>
          <vendor>ASM</vendor>
          <product>ASM-156FCC</product>
          <serial>0x00000000</serial>
        </monitorspec>
        <mode>
          <width>1920</width>
          <height>1080</height>
          <rate>60.002</rate>
        </mode>
      </monitor>
    </logicalmonitor>
  </configuration>
  <configuration>
    <layoutmode>logical</layoutmode>
    <logicalmonitor>
      <x>1920</x>
      <y>0</y>
      <scale>1</scale>
      <primary>yes</primary>
      <monitor>
        <monitorspec>
          <connector>DP-2</connector>
          <vendor>ACR</vendor>
          <product>VG271 P</product>
          <serial>0x85208c88</serial>
        </monitorspec>
        <mode>
          <width>1920</width>
          <height>1080</height>
          <rate>143.855</rate>
        </mode>
      </monitor>
    </logicalmonitor>
    <logicalmonitor>
      <x>0</x>
      <y>0</y>
      <scale>1</scale>
      <monitor>
        <monitorspec>
          <connector>HDMI-1</connector>
          <vendor>IOD</vendor>
          <product>LCD-GC242HX</product>
          <serial>0x01010101</serial>
        </monitorspec>
        <mode>
          <width>1920</width>
          <height>1080</height>
          <rate>143.996</rate>
        </mode>
      </monitor>
    </logicalmonitor>
  </configuration>
</monitors>"#;

    #[test]
    fn parses_and_round_trips_monitors_xml() {
        let cfgs = parse_monitors_xml(SAMPLE_MONITORS_XML).unwrap();
        assert_eq!(cfgs.len(), 2);
        assert_eq!(cfgs[0].logical_monitors[1].transform, MonitorTransform::Rotate90);
        assert!(cfgs[0].logical_monitors[1].transform.swaps_axes());
        assert_eq!(cfgs[1].logical_monitors[0].x, 1920);
        assert!(cfgs[1].logical_monitors[0].primary);

        let xml = serialize_monitors_xml(&cfgs);
        let reparsed = parse_monitors_xml(&xml).unwrap();
        assert_eq!(reparsed, cfgs);
    }

    #[test]
    fn matches_drm_hdmi_a_1_and_edid_fallback() {
        let cfgs = parse_monitors_xml(SAMPLE_MONITORS_XML).unwrap();
        let connected = vec![
            ConnectedMonitorInfo {
                connector: "DP-2".into(),
                vendor: "ACR".into(),
                product: "VG271 P".into(),
                serial: "0x85208c88".into(),
            },
            ConnectedMonitorInfo {
                connector: "HDMI-A-1".into(),
                vendor: "IOD".into(),
                product: "LCD-GC242HX".into(),
                serial: "0x01010101".into(),
            },
        ];
        let matched = match_monitors_config(&cfgs, &connected).unwrap();
        assert_eq!(matched.logical_monitors[0].x, 1920);

        let swapped = vec![
            ConnectedMonitorInfo {
                connector: "DP-9".into(),
                vendor: "ACR".into(),
                product: "VG271 P".into(),
                serial: "0x85208c88".into(),
            },
            ConnectedMonitorInfo {
                connector: "HDMI-A-9".into(),
                vendor: "ASM".into(),
                product: "ASM-156FCC".into(),
                serial: "0x00000000".into(),
            },
        ];
        let fallback = match_monitors_config(&cfgs, &swapped).unwrap();
        assert_eq!(fallback.logical_monitors[0].x, 1080);
    }

    #[test]
    fn parses_live_user_monitors_xml_if_present() {
        let path = std::path::Path::new("/home/takeshi/.config/monitors.xml");
        if path.is_file() {
            let raw = std::fs::read_to_string(path).unwrap();
            let cfgs = parse_monitors_xml(&raw).unwrap();
            assert!(!cfgs.is_empty(), "expected at least one saved monitor configuration");
        }
    }

    #[test]
    fn four_monitor_grid_round_trip_match_upsert_and_atomic_save() {
        let make_lm = |x: i32,
                       y: i32,
                       scale: f64,
                       primary: bool,
                       transform: MonitorTransform,
                       conn: &str,
                       product: &str,
                       serial: &str| LogicalMonitorConfig {
            x,
            y,
            scale,
            primary,
            transform,
            monitors: vec![(
                MonitorSpec {
                    connector: conn.into(),
                    vendor: "RGO".into(),
                    product: product.into(),
                    serial: serial.into(),
                },
                MonitorModeSpec {
                    width: 1920,
                    height: 1080,
                    rate: 144.0,
                },
            )],
        };

        let quad_cfg = MonitorConfig {
            layout_mode: "logical".into(),
            logical_monitors: vec![
                make_lm(0, 0, 1.0, true, MonitorTransform::Normal, "DP-1", "M1", "001"),
                make_lm(1920, 0, 1.25, false, MonitorTransform::Rotate90, "DP-2", "M2", "002"),
                make_lm(0, 1080, 1.0, false, MonitorTransform::Rotate180, "HDMI-1", "M3", "003"),
                make_lm(1920, 1536, 1.5, false, MonitorTransform::Rotate270, "HDMI-2", "M4", "004"),
            ],
        };
        let dual_cfg = MonitorConfig {
            layout_mode: "logical".into(),
            logical_monitors: vec![
                make_lm(0, 0, 1.0, true, MonitorTransform::Normal, "DP-1", "M1", "001"),
                make_lm(1920, 0, 1.0, false, MonitorTransform::Normal, "DP-2", "M2", "002"),
            ],
        };

        let combined = upsert_monitors_config(&[dual_cfg.clone()], quad_cfg.clone());
        assert_eq!(combined.len(), 2, "2-monitor and 4-monitor configs should coexist");

        let updated_quad = MonitorConfig {
            layout_mode: "logical".into(),
            logical_monitors: vec![
                make_lm(1080, 0, 1.0, true, MonitorTransform::Normal, "DP-1", "M1", "001"),
                make_lm(0, 0, 1.0, false, MonitorTransform::Rotate90, "DP-2", "M2", "002"),
                make_lm(1080, 1080, 1.0, false, MonitorTransform::Rotate180, "HDMI-A-1", "M3", "003"),
                make_lm(3000, 0, 1.5, false, MonitorTransform::Rotate270, "HDMI-A-2", "M4", "004"),
            ],
        };
        let upserted = upsert_monitors_config(&combined, updated_quad.clone());
        assert_eq!(upserted.len(), 2, "matching 4-monitor setup should replace old 4-monitor setup");
        assert_eq!(upserted[0], updated_quad);
        assert_eq!(upserted[1], dual_cfg);

        let dir = std::env::temp_dir().join(format!("ringo-ipc-mon-test-{}", std::process::id()));
        let path = dir.join("monitors.xml");
        save_monitors_xml(&path, &upserted).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let reparsed = parse_monitors_xml(&raw).unwrap();
        assert_eq!(reparsed, upserted);

        let connected = vec![
            ConnectedMonitorInfo { connector: "DP-1".into(), vendor: "RGO".into(), product: "M1".into(), serial: "001".into() },
            ConnectedMonitorInfo { connector: "DP-2".into(), vendor: "RGO".into(), product: "M2".into(), serial: "002".into() },
            ConnectedMonitorInfo { connector: "HDMI-A-1".into(), vendor: "RGO".into(), product: "M3".into(), serial: "003".into() },
            ConnectedMonitorInfo { connector: "HDMI-A-2".into(), vendor: "RGO".into(), product: "M4".into(), serial: "004".into() },
        ];
        let matched = match_monitors_config(&reparsed, &connected).unwrap();
        assert_eq!(matched.logical_monitors.len(), 4);
        assert_eq!(matched.logical_monitors[0].x, 1080);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
