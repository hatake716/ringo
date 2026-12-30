//! Custom GLES2 shaders compiled once per `GlesRenderer` and cached cleanly:
//! - Rounded corners + exterior shadow + Light/Dark 1px border (`desktop/ringo/ui/tokens.json`)
//! - Dual-pass Kawase blur / Liquid Glass frosted tint
//! - True 2-phase macOS Magic Lamp (Genie) S-curve funnel warp for minimize / unminimize

use smithay::backend::renderer::gles::{GlesError, GlesRenderer, GlesTexProgram, UniformName, UniformType};

/// Squircle SDF rounded-corner clip with subtle 1px border (matches `WINDOW_BORDER` in `tokens.json`)
/// and full `uv_rect` + `y_sign` handling for `y_inverted` DMA-BUF/EGL and `wp_viewport` surfaces.
const ROUNDED_CORNER_FRAG: &str = r#"
#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;

uniform vec2 geo_size;
uniform float corner_radius;
uniform vec4 border_color;
uniform float border_width;
uniform float smoothing;
uniform vec4 uv_rect;
uniform float y_sign;
uniform float ssd_attached;

float squircle_sdf(vec2 p, vec2 b, float r, float smooth_k) {
    vec2 q = abs(p) - b + vec2(r);
    vec2 o = max(q, 0.0);
    float outside;
    if (o.x <= 0.0001) {
        outside = o.y;
    } else if (o.y <= 0.0001) {
        outside = o.x;
    } else {
        float n = mix(2.0, 4.0, clamp(smooth_k, 0.0, 1.0));
        outside = pow(pow(o.x, n) + pow(o.y, n), 1.0 / n);
    }
    return outside + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    float nx = (v_coords.x - uv_rect.x) / max(uv_rect.z, 0.00001);
    float ny = (v_coords.y * y_sign - uv_rect.y) / max(uv_rect.w, 0.00001);
    vec2 half_sz = geo_size * 0.5;
    vec2 pos = vec2(nx, ny) * geo_size - half_sz;
    if (ssd_attached > 0.5) {
        // Extend the top edge upward past the surface top so SSD titlebar joins flush with
        // mask == 1.0 and no duplicate top border while preserving side borders & bottom radius.
        pos.y += 10.0;
        half_sz.y += 10.0;
    }
    // Interior fast path: skip SDF & pow() for >90% of pixels strictly inside corners & border.
    float inset = corner_radius + border_width + 1.0;
    if (abs(pos.x) <= half_sz.x - inset && abs(pos.y) <= half_sz.y - inset) {
        gl_FragColor = color * alpha;
        return;
    }
    float d = squircle_sdf(pos, half_sz, corner_radius, smoothing);
    float mask = 1.0 - smoothstep(-0.75, 0.75, d);
    if (mask <= 0.001) {
        discard;
    }

    float border_mask = smoothstep(-border_width - 0.75, -border_width + 0.75, d) * mask;
    float ba = border_mask * border_color.a;
    // Smithay Wayland textures are premultiplied; composite straight border_color over premultiplied color.
    vec3 out_rgb = color.rgb * (1.0 - ba) + border_color.rgb * ba;
    float out_a = color.a * (1.0 - ba) + ba;
    gl_FragColor = vec4(out_rgb, out_a) * (mask * alpha);
}
"#;

/// Kawase downsample blur kernel for the strictly bounded 2-FBO-per-output glass pool.
const KAWASE_BLUR_FRAG: &str = r#"
#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;

uniform vec2 tex_offset;
uniform float blur_radius;

void main() {
    vec2 d = tex_offset * blur_radius;
    vec4 c = texture2D(tex, v_coords + vec2(-d.x, -d.y));
    c += texture2D(tex, v_coords + vec2(d.x, -d.y));
    c += texture2D(tex, v_coords + vec2(d.x, d.y));
    c += texture2D(tex, v_coords + vec2(-d.x, d.y));
    c *= 0.25;
#if defined(NO_ALPHA)
    c = vec4(c.rgb, 1.0);
#endif
    gl_FragColor = c * alpha;
}
"#;

/// Liquid Glass composite shader: rounded SDF mask, tint mix, and top-edge specular highlight.
const LIQUID_GLASS_FRAG: &str = r#"
#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;

uniform vec2 geo_size;
uniform float corner_radius;
uniform vec4 tint_color;
uniform float edge_highlight;

float rounded_box_sdf(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 pos = v_coords * geo_size - geo_size * 0.5;
    float d = rounded_box_sdf(pos, geo_size * 0.5, corner_radius);
    float mask = 1.0 - smoothstep(-0.75, 0.75, d);
    vec4 bg = texture2D(tex, v_coords);
    vec3 mixed = mix(bg.rgb, tint_color.rgb, tint_color.a);
    float rim = smoothstep(-2.0, 0.0, d) * (1.0 - v_coords.y * 0.6) * edge_highlight;
    mixed += vec3(rim);
    gl_FragColor = vec4(mixed * mask * alpha, mask * alpha);
}
"#;

/// True 2-phase macOS Magic Lamp (Genie) warp shader:
/// - Phase 1 (`0.00 -> 0.30`): Bottom stretches down toward the target Dock icon while the left
///   and right edges curve smoothly inward along a cosine S-curve funnel.
/// - Phase 2 (`0.30 -> 1.00`): The top edge slides down through the stationary S-curve funnel
///   into the Dock icon with anti-aliased curved edges and a soft final tuck fade.
const MAGIC_LAMP_FRAG: &str = r#"
#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;

uniform float progress;
uniform vec4 win_rect;
uniform vec4 icon_rect;
uniform vec4 dst_rect;
uniform vec4 uv_rect;
uniform float y_sign;
uniform float ssd_attached;

void main() {
    float p = clamp(progress, 0.0, 1.0);
    float nx = (v_coords.x - uv_rect.x) / max(uv_rect.z, 0.00001);
    float ny = (v_coords.y * y_sign - uv_rect.y) / max(uv_rect.w, 0.00001);

    float wx = dst_rect.x + nx * dst_rect.z;
    float wy = dst_rect.y + ny * dst_rect.w;

    float k = clamp(p / 0.30, 0.0, 1.0);
    float j = clamp((p - 0.30) / 0.70, 0.0, 1.0);
    float win_top = win_rect.y;
    float icon_bot = max(icon_rect.y + icon_rect.w * 0.5, win_top + 4.0);
    float travel_y = max(icon_bot - win_top, 1.0);

    float gy = clamp((wy - win_top) / travel_y, 0.0, 1.0);
    float funnel = (0.5 - 0.5 * cos(gy * 3.14159265)) * k;

    float left_edge = mix(win_rect.x, icon_rect.x, funnel);
    float right_edge = mix(win_rect.x + win_rect.z, icon_rect.x + icon_rect.z, funnel);
    float span_x = max(right_edge - left_edge, 1.0);

    float u_src = (wx - left_edge) / span_x;
    // During Phase 2 (j: 0->1), lower rows flow smoothly into the dock icon instead of pure squish.
    float v_src = ny * (1.0 - 0.55 * j);

    float px_u = 1.25 / span_x;
    float edge_mask = smoothstep(-px_u, px_u, u_src) * (1.0 - smoothstep(1.0 - px_u, 1.0 + px_u, u_src));
    if (edge_mask <= 0.001 || v_src < 0.0 || v_src > 1.0) {
        discard;
    }

    vec2 sample_uv = vec2(
        uv_rect.x + clamp(u_src, 0.0, 1.0) * uv_rect.z,
        (uv_rect.y + clamp(v_src, 0.0, 1.0) * uv_rect.w) * y_sign
    );
    vec4 c = texture2D(tex, sample_uv);
#if defined(NO_ALPHA)
    c = vec4(c.rgb, 1.0);
#endif
    float fade = 1.0 - smoothstep(0.86, 1.0, p);
    gl_FragColor = c * (alpha * edge_mask * fade);
}
"#;

pub struct RingoShaders {
    pub rounded_corner: GlesTexProgram,
    pub kawase_blur: GlesTexProgram,
    pub liquid_glass: GlesTexProgram,
    pub magic_lamp: GlesTexProgram,
}

impl RingoShaders {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let rounded_corner = renderer.compile_custom_texture_shader(
            ROUNDED_CORNER_FRAG,
            &[
                UniformName::new("geo_size", UniformType::_2f),
                UniformName::new("corner_radius", UniformType::_1f),
                UniformName::new("border_color", UniformType::_4f),
                UniformName::new("border_width", UniformType::_1f),
                UniformName::new("smoothing", UniformType::_1f),
                UniformName::new("uv_rect", UniformType::_4f),
                UniformName::new("y_sign", UniformType::_1f),
                UniformName::new("ssd_attached", UniformType::_1f),
            ],
        )?;
        let kawase_blur = renderer.compile_custom_texture_shader(
            KAWASE_BLUR_FRAG,
            &[
                UniformName::new("tex_offset", UniformType::_2f),
                UniformName::new("blur_radius", UniformType::_1f),
            ],
        )?;
        let liquid_glass = renderer.compile_custom_texture_shader(
            LIQUID_GLASS_FRAG,
            &[
                UniformName::new("geo_size", UniformType::_2f),
                UniformName::new("corner_radius", UniformType::_1f),
                UniformName::new("tint_color", UniformType::_4f),
                UniformName::new("edge_highlight", UniformType::_1f),
            ],
        )?;
        let magic_lamp = renderer.compile_custom_texture_shader(
            MAGIC_LAMP_FRAG,
            &[
                UniformName::new("progress", UniformType::_1f),
                UniformName::new("win_rect", UniformType::_4f),
                UniformName::new("icon_rect", UniformType::_4f),
                UniformName::new("dst_rect", UniformType::_4f),
                UniformName::new("uv_rect", UniformType::_4f),
                UniformName::new("y_sign", UniformType::_1f),
                UniformName::new("ssd_attached", UniformType::_1f),
            ],
        )?;
        Ok(Self {
            rounded_corner,
            kawase_blur,
            liquid_glass,
            magic_lamp,
        })
    }
}
