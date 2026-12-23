//! Kitty Graphics Protocol (`APC G key=val,...;base64 ST`) parser and image store.

use std::collections::HashMap;
use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use flate2::read::ZlibDecoder;

const MAX_IMAGES: usize = 64;
const MAX_PIXEL_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct KittyImage {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 pixel data (`width * height * 4`).
    pub rgba: Vec<u8>,
    pub generation: u64,
}

#[derive(Clone, Debug)]
pub struct KittyPlacement {
    pub image_id: u32,
    pub placement_id: u32,
    pub abs_line: usize,
    pub col: usize,
    pub cols: u32,
    pub rows: u32,
    pub z_index: i32,
}

#[derive(Default)]
struct ChunkAssembly {
    params: HashMap<char, String>,
    data: Vec<u8>,
}

#[derive(Default)]
pub struct KittyGfxStore {
    next_id: u32,
    generation: u64,
    pub images: HashMap<u32, KittyImage>,
    pub placements: Vec<KittyPlacement>,
    pending: Option<ChunkAssembly>,
}

impl KittyGfxStore {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            generation: 1,
            images: HashMap::new(),
            placements: Vec::new(),
            pending: None,
        }
    }

    pub fn clear(&mut self) {
        self.images.clear();
        self.placements.clear();
        self.pending = None;
    }

    /// Handles an APC payload after stripping the leading `'G'`.
    /// Returns an optional response sequence (e.g. `\x1b_Gi=1;OK\x1b\\`).
    pub fn handle_apc(
        &mut self,
        payload: &str,
        cursor_abs_line: usize,
        cursor_col: usize,
    ) -> Option<String> {
        let (ctrl_str, b64_data) = match payload.split_once(';') {
            Some((c, d)) => (c, d),
            None => (payload, ""),
        };

        let mut params = HashMap::new();
        for part in ctrl_str.split(',') {
            if let Some((k, v)) = part.split_once('=') {
                if let Some(kc) = k.chars().next() {
                    if k.len() == 1 {
                        params.insert(kc, v.to_string());
                    }
                }
            }
        }

        let more = params.get(&'m').and_then(|v| v.parse::<u8>().ok()).unwrap_or(0) == 1;
        let quiet = params.get(&'q').and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);

        let clean_b64: Vec<u8> = b64_data
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        let decoded_chunk = if clean_b64.is_empty() {
            Vec::new()
        } else {
            match BASE64.decode(&clean_b64) {
                Ok(d) => d,
                Err(_) => {
                    self.pending = None;
                    return if quiet < 2 {
                        Some("\x1b_G;EINVAL:invalid base64\x1b\\".to_string())
                    } else {
                        None
                    };
                }
            }
        };

        let (eff_params, raw_bytes) = if let Some(mut asm) = self.pending.take() {
            if asm.data.len() + decoded_chunk.len() <= MAX_PIXEL_BYTES {
                asm.data.extend_from_slice(&decoded_chunk);
            }
            if more {
                self.pending = Some(asm);
                return None;
            }
            (asm.params, asm.data)
        } else if more {
            self.pending = Some(ChunkAssembly {
                params,
                data: decoded_chunk,
            });
            return None;
        } else {
            (params, decoded_chunk)
        };

        let action = eff_params
            .get(&'a')
            .and_then(|v| v.chars().next())
            .unwrap_or('T');
        let id = eff_params
            .get(&'i')
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);
        let placement_id = eff_params
            .get(&'p')
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);

        let respond = |ok_id: u32, err: Option<&str>| -> Option<String> {
            match err {
                Some(msg) if quiet < 2 => {
                    if ok_id > 0 {
                        Some(format!("\x1b_Gi={ok_id};{msg}\x1b\\"))
                    } else {
                        Some(format!("\x1b_G;{msg}\x1b\\"))
                    }
                }
                None if quiet == 0 && ok_id > 0 => Some(format!("\x1b_Gi={ok_id};OK\x1b\\")),
                _ => None,
            }
        };

        match action {
            'd' => {
                let what = eff_params.get(&'d').and_then(|v| v.chars().next()).unwrap_or('a');
                match what {
                    'a' | 'A' => self.placements.clear(),
                    'i' | 'I' if id > 0 => {
                        self.placements.retain(|p| p.image_id != id);
                        if what == 'I' {
                            self.images.remove(&id);
                        }
                    }
                    _ => {}
                }
                respond(id, None)
            }
            'q' => {
                if let Err(e) = decode_image(&eff_params, &raw_bytes) {
                    return respond(id, Some(e));
                }
                respond(id.max(1), None)
            }
            't' | 'T' | 'p' => {
                let img_id = if id > 0 {
                    id
                } else {
                    let nid = self.next_id;
                    self.next_id = self.next_id.wrapping_add(1).max(1);
                    nid
                };

                if action == 't' || action == 'T' {
                    let (width, height, rgba) = match decode_image(&eff_params, &raw_bytes) {
                        Ok(img) => img,
                        Err(e) => return respond(id, Some(e)),
                    };
                    if self.images.len() >= MAX_IMAGES {
                        if let Some(&evict) = self.images.keys().next() {
                            self.images.remove(&evict);
                            self.placements.retain(|p| p.image_id != evict);
                        }
                    }
                    self.generation += 1;
                    self.images.insert(
                        img_id,
                        KittyImage {
                            id: img_id,
                            width,
                            height,
                            rgba,
                            generation: self.generation,
                        },
                    );
                }

                if action == 'T' || action == 'p' {
                    if !self.images.contains_key(&img_id) {
                        return respond(img_id, Some("ENOENT:image not found"));
                    }
                    let cols = eff_params
                        .get(&'c')
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(0);
                    let rows = eff_params
                        .get(&'r')
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(0);
                    let z_index = eff_params
                        .get(&'z')
                        .and_then(|v| v.parse::<i32>().ok())
                        .unwrap_or(0);
                    self.placements.push(KittyPlacement {
                        image_id: img_id,
                        placement_id,
                        abs_line: cursor_abs_line,
                        col: cursor_col,
                        cols,
                        rows,
                        z_index,
                    });
                }

                respond(id, None)
            }
            _ => None,
        }
    }
}

fn decode_image(
    params: &HashMap<char, String>,
    raw: &[u8],
) -> Result<(u32, u32, Vec<u8>), &'static str> {
    let format = params.get(&'f').and_then(|v| v.parse::<u32>().ok()).unwrap_or(32);
    let compressed = params.get(&'o').map(|v| v.as_str()) == Some("z");

    let data = if compressed {
        let decoder = ZlibDecoder::new(raw);
        let mut out = Vec::new();
        decoder
            .take((MAX_PIXEL_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .map_err(|_| "EINVAL:zlib decode failed")?;
        if out.len() > MAX_PIXEL_BYTES {
            return Err("EINVAL:image too large");
        }
        out
    } else {
        raw.to_vec()
    };

    match format {
        100 => {
            // PNG
            let decoder = png::Decoder::new(data.as_slice());
            let mut reader = decoder.read_info().map_err(|_| "EINVAL:invalid png")?;
            let buf_size = reader.output_buffer_size();
            if buf_size > MAX_PIXEL_BYTES {
                return Err("EINVAL:png too large");
            }
            let mut buf = vec![0; buf_size];
            let info = reader
                .next_frame(&mut buf)
                .map_err(|_| "EINVAL:png frame error")?;
            let bytes = &buf[..info.buffer_size()];
            let rgba = match info.color_type {
                png::ColorType::Rgba => bytes.to_vec(),
                png::ColorType::Rgb => {
                    let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                    for px in bytes.chunks_exact(3) {
                        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                    out
                }
                png::ColorType::Grayscale => {
                    let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                    for &g in bytes {
                        out.extend_from_slice(&[g, g, g, 255]);
                    }
                    out
                }
                png::ColorType::GrayscaleAlpha => {
                    let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
                    for px in bytes.chunks_exact(2) {
                        out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                    }
                    out
                }
                png::ColorType::Indexed => return Err("EINVAL:indexed png unsupported"),
            };
            Ok((info.width, info.height, rgba))
        }
        32 => {
            let w = params
                .get(&'s')
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or("EINVAL:missing s")?;
            let h = params
                .get(&'v')
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or("EINVAL:missing v")?;
            let expected = (w as usize)
                .checked_mul(h as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or("EINVAL:overflow")?;
            if expected > MAX_PIXEL_BYTES || data.len() < expected {
                return Err("EINVAL:rgba size mismatch");
            }
            Ok((w, h, data[..expected].to_vec()))
        }
        24 => {
            let w = params
                .get(&'s')
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or("EINVAL:missing s")?;
            let h = params
                .get(&'v')
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or("EINVAL:missing v")?;
            let expected = (w as usize)
                .checked_mul(h as usize)
                .and_then(|n| n.checked_mul(3))
                .ok_or("EINVAL:overflow")?;
            if expected > MAX_PIXEL_BYTES || data.len() < expected {
                return Err("EINVAL:rgb size mismatch");
            }
            let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for px in data[..expected].chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Ok((w, h, rgba))
        }
        _ => Err("EINVAL:unsupported format"),
    }
}
