//! Pure-Rust TrueType (SFNT) outline parser and bundled font resolver for the glass clock.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const BUNDLED_FAMILIES: &[(&str, &str)] = &[
    ("Antonio", "Antonio"),
    ("Barlow Condensed", "BarlowCondensed"),
    ("Saira Extra Condensed", "SairaExtraCondensed"),
    ("Sofia Sans Extra Condensed", "SofiaSansExtraCondensed"),
];

const BUNDLED_WEIGHTS: &[(i32, &str)] = &[
    (300, "Light"),
    (400, "Regular"),
    (600, "SemiBold"),
    (700, "Bold"),
];

/// Parses weight number (100..=900) from a font description suffix like "SemiBold" or "Light".
pub fn parse_weight_suffix(suffix: &str) -> i32 {
    let lower = suffix.to_ascii_lowercase();
    for tok in lower.split(|c: char| !c.is_alphanumeric()) {
        if tok.is_empty() {
            continue;
        }
        if let Ok(num) = tok.parse::<i32>() {
            if (100..=1000).contains(&num) {
                return num;
            }
        }
        match tok {
            "thin" | "hairline" => return 100,
            "extralight" | "ultralight" => return 200,
            "light" => return 300,
            "semilight" | "book" => return 350,
            "regular" | "normal" => return 400,
            "medium" => return 500,
            "semibold" | "demibold" | "demi" => return 600,
            "bold" => return 700,
            "extrabold" | "ultrabold" => return 800,
            "black" | "heavy" => return 900,
            _ => {}
        }
    }
    400
}

/// Resolves a bundled TTF path under `<extension_path>/fonts/<Family>-<Weight>.ttf`, or `None`.
pub fn bundled_font_file(extension_path: &Path, description: &str) -> Option<PathBuf> {
    let trimmed = description.trim();
    let (family, file_prefix) = BUNDLED_FAMILIES.iter().find(|&&(name, _)| {
        trimmed == name || trimmed.starts_with(&format!("{name} "))
    })?;
    let weight = parse_weight_suffix(&trimmed[family.len()..]);
    let &(_, weight_name) = BUNDLED_WEIGHTS
        .iter()
        .min_by_key(|&&(w, _)| (w - weight).abs())?;
    Some(
        extension_path
            .join("fonts")
            .join(format!("{file_prefix}-{weight_name}.ttf")),
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    pub on_curve: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphBox {
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlyphOutline {
    pub bounds: GlyphBox,
    pub contours: Vec<Vec<Point>>,
    pub advance_width: u16,
    pub lsb: i16,
}

/// Callback target receiving scaled 2D vector outline commands.
pub trait PathSink {
    fn move_to(&mut self, x: f64, y: f64);
    fn line_to(&mut self, x: f64, y: f64);
    fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64);
    fn close_path(&mut self);
}

#[derive(Debug, Clone, Copy)]
struct TableRange {
    offset: usize,
    length: usize,
}

#[derive(Debug, Clone)]
pub struct TrueTypeFont {
    data: Vec<u8>,
    units_per_em: u16,
    ascent: i16,
    descent: i16,
    index_to_loc_format: i16,
    num_glyphs: u16,
    num_h_metrics: u16,
    glyf: TableRange,
    loca: TableRange,
    hmtx: TableRange,
    cmap: HashMap<u32, u16>,
    kern: HashMap<(u16, u16), i16>,
}

fn read_u16(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn read_i16(data: &[u8], off: usize) -> Option<i16> {
    read_u16(data, off).map(|v| v as i16)
}

fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

impl TrueTypeFont {
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        let num_tables = read_u16(&data, 4).ok_or("truncated sfnt header")? as usize;
        let mut tables: HashMap<[u8; 4], TableRange> = HashMap::new();
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            let tag_bytes = data.get(rec..rec + 4).ok_or("truncated table directory")?;
            let tag = [tag_bytes[0], tag_bytes[1], tag_bytes[2], tag_bytes[3]];
            let offset = read_u32(&data, rec + 8).ok_or("bad table offset")? as usize;
            let length = read_u32(&data, rec + 12).ok_or("bad table length")? as usize;
            if offset + length <= data.len() {
                tables.insert(tag, TableRange { offset, length });
            }
        }

        let head = *tables.get(b"head").ok_or("missing head")?;
        let maxp = *tables.get(b"maxp").ok_or("missing maxp")?;
        let hhea = *tables.get(b"hhea").ok_or("missing hhea")?;
        let hmtx = *tables.get(b"hmtx").ok_or("missing hmtx")?;
        let loca = *tables.get(b"loca").ok_or("missing loca")?;
        let glyf = *tables.get(b"glyf").ok_or("missing glyf")?;
        let cmap_tbl = *tables.get(b"cmap").ok_or("missing cmap")?;

        let units_per_em = read_u16(&data, head.offset + 18).ok_or("bad unitsPerEm")?;
        if units_per_em == 0 {
            return Err("unitsPerEm is zero".to_string());
        }
        let index_to_loc_format = read_i16(&data, head.offset + 50).ok_or("bad loca format")?;
        let num_glyphs = read_u16(&data, maxp.offset + 4).ok_or("bad numGlyphs")?;
        let ascent = read_i16(&data, hhea.offset + 4).ok_or("bad ascent")?;
        let descent = read_i16(&data, hhea.offset + 6).ok_or("bad descent")?;
        let num_h_metrics = read_u16(&data, hhea.offset + 34).ok_or("bad numberOfHMetrics")?;

        let cmap = parse_cmap(&data, cmap_tbl)?;
        let kern = tables
            .get(b"kern")
            .map(|k| parse_kern(&data, *k))
            .unwrap_or_default();

        Ok(Self {
            data,
            units_per_em,
            ascent,
            descent,
            index_to_loc_format,
            num_glyphs,
            num_h_metrics,
            glyf,
            loca,
            hmtx,
            cmap,
            kern,
        })
    }

    pub fn units_per_em(&self) -> u16 {
        self.units_per_em
    }

    pub fn ascent(&self) -> i16 {
        self.ascent
    }

    pub fn descent(&self) -> i16 {
        self.descent
    }

    pub fn glyph_id(&self, ch: char) -> u16 {
        self.cmap.get(&(ch as u32)).copied().unwrap_or(0)
    }

    pub fn advance_and_lsb(&self, glyph_id: u16) -> (u16, i16) {
        let gid = glyph_id as usize;
        let nh = self.num_h_metrics as usize;
        if nh == 0 {
            return (0, 0);
        }
        if gid < nh {
            let off = self.hmtx.offset + gid * 4;
            let adv = read_u16(&self.data, off).unwrap_or(0);
            let lsb = read_i16(&self.data, off + 2).unwrap_or(0);
            (adv, lsb)
        } else {
            let last_off = self.hmtx.offset + (nh - 1) * 4;
            let adv = read_u16(&self.data, last_off).unwrap_or(0);
            let lsb_off = self.hmtx.offset + nh * 4 + (gid - nh) * 2;
            let lsb = read_i16(&self.data, lsb_off).unwrap_or(0);
            (adv, lsb)
        }
    }

    pub fn kerning(&self, left: u16, right: u16) -> i16 {
        self.kern.get(&(left, right)).copied().unwrap_or(0)
    }

    fn glyph_range(&self, glyph_id: u16) -> Option<(usize, usize)> {
        if glyph_id >= self.num_glyphs {
            return None;
        }
        let gid = glyph_id as usize;
        let (start, end) = if self.index_to_loc_format == 0 {
            let s = read_u16(&self.data, self.loca.offset + gid * 2)? as usize * 2;
            let e = read_u16(&self.data, self.loca.offset + (gid + 1) * 2)? as usize * 2;
            (s, e)
        } else {
            let s = read_u32(&self.data, self.loca.offset + gid * 4)? as usize;
            let e = read_u32(&self.data, self.loca.offset + (gid + 1) * 4)? as usize;
            (s, e)
        };
        if end <= start || self.glyf.offset + end > self.data.len() || end > self.glyf.length {
            return None;
        }
        Some((self.glyf.offset + start, self.glyf.offset + end))
    }

    pub fn glyph_outline(&self, ch: char) -> Option<GlyphOutline> {
        let gid = self.glyph_id(ch);
        self.glyph_outline_by_id(gid, 0)
    }

    fn glyph_outline_by_id(&self, glyph_id: u16, depth: u8) -> Option<GlyphOutline> {
        let (advance_width, lsb) = self.advance_and_lsb(glyph_id);
        let Some((off, end)) = self.glyph_range(glyph_id) else {
            return Some(GlyphOutline {
                bounds: GlyphBox {
                    x_min: 0,
                    y_min: 0,
                    x_max: 0,
                    y_max: 0,
                },
                contours: Vec::new(),
                advance_width,
                lsb,
            });
        };
        if depth > 12 {
            return None;
        }

        let n_contours = read_i16(&self.data, off)?;
        let bounds = GlyphBox {
            x_min: read_i16(&self.data, off + 2)?,
            y_min: read_i16(&self.data, off + 4)?,
            x_max: read_i16(&self.data, off + 6)?,
            y_max: read_i16(&self.data, off + 8)?,
        };
        let mut cursor = off + 10;
        let mut contours = Vec::new();

        if n_contours > 0 {
            let nc = n_contours as usize;
            let mut end_pts = Vec::with_capacity(nc);
            for _ in 0..nc {
                end_pts.push(read_u16(&self.data, cursor)? as usize);
                cursor += 2;
            }
            let num_pts = *end_pts.last()? + 1;
            let instr_len = read_u16(&self.data, cursor)? as usize;
            cursor += 2 + instr_len;

            let mut flags = Vec::with_capacity(num_pts);
            while flags.len() < num_pts && cursor < end {
                let f = self.data[cursor];
                cursor += 1;
                flags.push(f);
                if (f & 0x08) != 0 && cursor < end {
                    let rep = self.data[cursor] as usize;
                    cursor += 1;
                    for _ in 0..rep {
                        if flags.len() < num_pts {
                            flags.push(f);
                        }
                    }
                }
            }
            if flags.len() != num_pts {
                return None;
            }

            let mut xs = vec![0i32; num_pts];
            let mut x = 0i32;
            for i in 0..num_pts {
                let f = flags[i];
                if (f & 0x02) != 0 {
                    let d = *self.data.get(cursor)? as i32;
                    cursor += 1;
                    x += if (f & 0x10) != 0 { d } else { -d };
                } else if (f & 0x10) == 0 {
                    x += read_i16(&self.data, cursor)? as i32;
                    cursor += 2;
                }
                xs[i] = x;
            }

            let mut ys = vec![0i32; num_pts];
            let mut y = 0i32;
            for i in 0..num_pts {
                let f = flags[i];
                if (f & 0x04) != 0 {
                    let d = *self.data.get(cursor)? as i32;
                    cursor += 1;
                    y += if (f & 0x20) != 0 { d } else { -d };
                } else if (f & 0x20) == 0 {
                    y += read_i16(&self.data, cursor)? as i32;
                    cursor += 2;
                }
                ys[i] = y;
            }

            let mut start = 0usize;
            for &end_pt in &end_pts {
                if end_pt < start || end_pt >= num_pts {
                    break;
                }
                let mut pts = Vec::with_capacity(end_pt - start + 1);
                for idx in start..=end_pt {
                    pts.push(Point {
                        x: xs[idx] as f64,
                        y: ys[idx] as f64,
                        on_curve: (flags[idx] & 0x01) != 0,
                    });
                }
                contours.push(pts);
                start = end_pt + 1;
            }
        } else if n_contours < 0 {
            let mut more = true;
            while more && cursor + 4 <= end {
                let comp_flags = read_u16(&self.data, cursor)?;
                let comp_gid = read_u16(&self.data, cursor + 2)?;
                cursor += 4;
                let (tx, ty) = if (comp_flags & 0x0001) != 0 {
                    let a = read_i16(&self.data, cursor)? as f64;
                    let b = read_i16(&self.data, cursor + 2)? as f64;
                    cursor += 4;
                    (a, b)
                } else {
                    let a = (*self.data.get(cursor)? as i8) as f64;
                    let b = (*self.data.get(cursor + 1)? as i8) as f64;
                    cursor += 2;
                    (a, b)
                };
                let (mut xx, mut xy, mut yx, mut yy) = (1.0f64, 0.0f64, 0.0f64, 1.0f64);
                if (comp_flags & 0x0008) != 0 {
                    let s = read_i16(&self.data, cursor)? as f64 / 16384.0;
                    cursor += 2;
                    xx = s;
                    yy = s;
                } else if (comp_flags & 0x0040) != 0 {
                    xx = read_i16(&self.data, cursor)? as f64 / 16384.0;
                    yy = read_i16(&self.data, cursor + 2)? as f64 / 16384.0;
                    cursor += 4;
                } else if (comp_flags & 0x0080) != 0 {
                    xx = read_i16(&self.data, cursor)? as f64 / 16384.0;
                    xy = read_i16(&self.data, cursor + 2)? as f64 / 16384.0;
                    yx = read_i16(&self.data, cursor + 4)? as f64 / 16384.0;
                    yy = read_i16(&self.data, cursor + 6)? as f64 / 16384.0;
                    cursor += 8;
                }

                if let Some(sub) = self.glyph_outline_by_id(comp_gid, depth + 1) {
                    let tx_val = if (comp_flags & 0x0002) != 0 { tx } else { 0.0 };
                    let ty_val = if (comp_flags & 0x0002) != 0 { ty } else { 0.0 };
                    for mut c in sub.contours {
                        for p in &mut c {
                            let nx = xx * p.x + xy * p.y + tx_val;
                            let ny = yx * p.x + yy * p.y + ty_val;
                            p.x = nx;
                            p.y = ny;
                        }
                        contours.push(c);
                    }
                }
                more = (comp_flags & 0x0020) != 0;
            }
        }

        Some(GlyphOutline {
            bounds,
            contours,
            advance_width,
            lsb,
        })
    }

    /// Emits `outline` into `sink` with transform `(scale_x, scale_y, origin_x, origin_y)` (Y flipped down).
    pub fn trace_outline(
        &self,
        outline: &GlyphOutline,
        scale_x: f64,
        scale_y: f64,
        origin_x: f64,
        origin_y: f64,
        sink: &mut impl PathSink,
    ) {
        let map_pt = |p: Point| -> (f64, f64) {
            (origin_x + p.x * scale_x, origin_y - p.y * scale_y)
        };

        for contour in &outline.contours {
            if contour.is_empty() {
                continue;
            }
            let n = contour.len();
            let first_on = contour[0].on_curve;
            let (start_x, start_y) = if first_on {
                map_pt(contour[0])
            } else {
                let last = contour[n - 1];
                if last.on_curve {
                    map_pt(last)
                } else {
                    let (lx, ly) = map_pt(last);
                    let (fx, fy) = map_pt(contour[0]);
                    ((lx + fx) * 0.5, (ly + fy) * 0.5)
                }
            };
            sink.move_to(start_x, start_y);

            let mut i = if first_on { 1 } else { 0 };
            let end_idx = if first_on { n } else { n };
            while i < end_idx {
                let cur = contour[i % n];
                if cur.on_curve {
                    let (x, y) = map_pt(cur);
                    sink.line_to(x, y);
                    i += 1;
                } else {
                    let (cx, cy) = map_pt(cur);
                    let next = contour[(i + 1) % n];
                    if next.on_curve {
                        let (nx, ny) = map_pt(next);
                        sink.quad_to(cx, cy, nx, ny);
                        i += 2;
                    } else {
                        let (nx, ny) = map_pt(next);
                        sink.quad_to(cx, cy, (cx + nx) * 0.5, (cy + ny) * 0.5);
                        i += 1;
                    }
                }
            }
            if first_on {
                sink.line_to(start_x, start_y);
            }
            sink.close_path();
        }
    }
}

fn parse_cmap(data: &[u8], cmap: TableRange) -> Result<HashMap<u32, u16>, String> {
    let n_sub = read_u16(data, cmap.offset + 2).ok_or("bad cmap header")? as usize;
    let mut best_off = None;
    let mut best_prio = 0;

    for i in 0..n_sub {
        let rec = cmap.offset + 4 + i * 8;
        let plat = read_u16(data, rec).unwrap_or(0);
        let enc = read_u16(data, rec + 2).unwrap_or(0);
        let rel = read_u32(data, rec + 4).unwrap_or(0) as usize;
        let sub_off = cmap.offset + rel;
        let fmt = read_u16(data, sub_off).unwrap_or(0);
        let prio = match (plat, enc, fmt) {
            (3, 10, 12) | (0, 4, 12) => 4,
            (3, 1, 4) | (0, 3, 4) => 3,
            (_, _, 12) => 2,
            (_, _, 4) => 1,
            _ => 0,
        };
        if prio > best_prio {
            best_prio = prio;
            best_off = Some((fmt, sub_off));
        }
    }

    let Some((fmt, sub_off)) = best_off else {
        return Err("unsupported cmap subtable".to_string());
    };

    let mut map = HashMap::new();
    if fmt == 12 {
        let n_groups = read_u32(data, sub_off + 12).unwrap_or(0) as usize;
        for g in 0..n_groups {
            let rec = sub_off + 16 + g * 12;
            let start = read_u32(data, rec).unwrap_or(0);
            let end = read_u32(data, rec + 4).unwrap_or(0);
            let start_gid = read_u32(data, rec + 8).unwrap_or(0);
            for (k, cp) in (start..=end).enumerate() {
                if k > 65536 {
                    break;
                }
                map.insert(cp, (start_gid + k as u32) as u16);
            }
        }
    } else if fmt == 4 {
        let seg_count_x2 = read_u16(data, sub_off + 6).unwrap_or(0) as usize;
        let seg_count = seg_count_x2 / 2;
        let end_off = sub_off + 14;
        let start_off = end_off + seg_count_x2 + 2;
        let delta_off = start_off + seg_count_x2;
        let range_off = delta_off + seg_count_x2;

        for s in 0..seg_count {
            let end_code = read_u16(data, end_off + s * 2).unwrap_or(0xFFFF);
            let start_code = read_u16(data, start_off + s * 2).unwrap_or(0xFFFF);
            let id_delta = read_i16(data, delta_off + s * 2).unwrap_or(0);
            let id_range_offset = read_u16(data, range_off + s * 2).unwrap_or(0);
            if start_code > end_code || end_code == 0xFFFF {
                continue;
            }
            for cp in start_code..=end_code {
                let gid = if id_range_offset == 0 {
                    (cp as i32 + id_delta as i32) as u16
                } else {
                    let pos = range_off
                        + s * 2
                        + id_range_offset as usize
                        + ((cp - start_code) as usize) * 2;
                    let raw = read_u16(data, pos).unwrap_or(0);
                    if raw == 0 {
                        0
                    } else {
                        (raw as i32 + id_delta as i32) as u16
                    }
                };
                if gid != 0 {
                    map.insert(cp as u32, gid);
                }
            }
        }
    }
    Ok(map)
}

fn parse_kern(data: &[u8], kern: TableRange) -> HashMap<(u16, u16), i16> {
    let mut map = HashMap::new();
    let n_tables = read_u16(data, kern.offset + 2).unwrap_or(0) as usize;
    let mut off = kern.offset + 4;
    for _ in 0..n_tables {
        let len = read_u16(data, off + 2).unwrap_or(0) as usize;
        let cov = read_u16(data, off + 4).unwrap_or(0);
        let fmt = cov >> 8;
        if fmt == 0 && len >= 14 {
            let n_pairs = read_u16(data, off + 6).unwrap_or(0) as usize;
            let pairs_off = off + 14;
            for p in 0..n_pairs {
                let rec = pairs_off + p * 6;
                if rec + 6 > data.len() {
                    break;
                }
                let l = read_u16(data, rec).unwrap_or(0);
                let r = read_u16(data, rec + 2).unwrap_or(0);
                let val = read_i16(data, rec + 4).unwrap_or(0);
                map.insert((l, r), val);
            }
        }
        if len == 0 {
            break;
        }
        off += len;
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_bundled_font_names() {
        let root = Path::new("/tmp/ext");
        assert_eq!(
            bundled_font_file(root, "Antonio SemiBold").unwrap(),
            PathBuf::from("/tmp/ext/fonts/Antonio-SemiBold.ttf")
        );
        assert_eq!(
            bundled_font_file(root, "Barlow Condensed Light").unwrap(),
            PathBuf::from("/tmp/ext/fonts/BarlowCondensed-Light.ttf")
        );
        assert_eq!(
            bundled_font_file(root, "Sofia Sans Extra Condensed Bold").unwrap(),
            PathBuf::from("/tmp/ext/fonts/SofiaSansExtraCondensed-Bold.ttf")
        );
        assert!(bundled_font_file(root, "Cantarell Bold").is_none());
    }

    #[test]
    fn parses_real_bundled_ttf_if_present() {
        let candidate = Path::new("/etc/nixos/apps/liquid-glass-rs/assets/fonts/Antonio-Bold.ttf");
        if let Ok(bytes) = std::fs::read(candidate) {
            let font = TrueTypeFont::from_bytes(bytes).expect("parse Antonio-Bold.ttf");
            let g0 = font.glyph_outline('8').expect("glyph 8");
            assert!(!g0.contours.is_empty());
            assert!(g0.advance_width > 0);
        }
    }
}
