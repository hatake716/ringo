//! High-level glass clock digits builder matching `digits.js` / `glassText.js`.

use crate::glass_text::{
    encode_fields, max_depth, softened, FileFace, FontFace, GlyphFields, TallStyle,
};
use crate::truetype::TrueTypeFont;

pub const FIELD_RANGE: f64 = 48.0;
pub const MAX_BAND: f64 = 22.0;
pub const LENS_SOFTNESS: f64 = 0.35;

#[derive(Debug, Clone, PartialEq)]
pub struct DigitsRequest {
    pub text: String,
    pub font: String,
    pub size: f64,
    pub stretch: f64,
    pub height: f64,
    pub style: TallStyle,
}

#[derive(Debug, Clone)]
pub struct DigitsOutput {
    pub bytes: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub band: f64,
    pub digit_height: f64,
}

/// Renders `text` from a `FontFace` into `W x (2*H)` RGBA8 distance+lens texture bytes.
pub fn build_digits_from_face<F: FontFace>(
    face: F,
    text: &str,
    stretch: f64,
    height: f64,
    style: TallStyle,
) -> DigitsOutput {
    let mut fields = GlyphFields::new(face, FIELD_RANGE, stretch, height, style);
    build_digits_with_fields(&mut fields, text)
}

/// Renders `text` reusing a cached `GlyphFields<F>` instance.
pub fn build_digits_with_fields<F: FontFace>(
    fields: &mut GlyphFields<F>,
    text: &str,
) -> DigitsOutput {
    let field = fields.field_for(text);
    let band = max_depth(&field).clamp(2.0, MAX_BAND);
    let lens = softened(&field, band * LENS_SOFTNESS);
    let bytes = encode_fields(&field, &lens, FIELD_RANGE);
    DigitsOutput {
        bytes,
        width: field.width,
        height: field.height,
        band,
        digit_height: fields.digit_height(),
    }
}

/// Convenience builder directly from raw TTF bytes.
pub fn build_digits_from_ttf(
    ttf_bytes: Vec<u8>,
    req: &DigitsRequest,
) -> Result<DigitsOutput, String> {
    let font = TrueTypeFont::from_bytes(ttf_bytes)?;
    let face = FileFace::new(font, req.size);
    Ok(build_digits_from_face(
        face,
        &req.text,
        req.stretch,
        req.height,
        req.style,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn digits_builder_computes_band_and_bytes() {
        let candidate = Path::new("/etc/nixos/apps/liquid-glass-rs/assets/fonts/Antonio-Bold.ttf");
        if let Ok(bytes) = std::fs::read(candidate) {
            let req = DigitsRequest {
                text: "09:41".to_string(),
                font: "Antonio Bold".to_string(),
                size: 80.0,
                stretch: 1.0,
                height: 1.0,
                style: TallStyle::Even,
            };
            let out = build_digits_from_ttf(bytes, &req).unwrap();
            assert_eq!(out.bytes.len(), out.width * out.height * 2 * 4);
            assert!(out.band >= 2.0 && out.band <= MAX_BAND);
            assert!(out.digit_height > 20.0);
        }
    }
}
