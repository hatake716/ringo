//! アートワークの取得・切り抜き・キャッシュ・代わりの絵。

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gdk_pixbuf::prelude::*;
use gtk::cairo;
use gtk::gdk;
use lofty::picture::PictureType;
use lofty::prelude::*;
use lofty::probe::Probe;
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};
use url::Url;

use crate::common::{log, monotonic_secs, xdg_cache_home, VERSION};
use crate::protocol::{is_url, is_youtube_bridge, track_key, Track};

pub const MAX_CACHE_PX: i32 = 600;
pub const TIMEOUT: f64 = 4.0;
pub const FETCH_DEADLINE: f64 = 12.0;
pub const MAX_BYTES: usize = 16 << 20;
pub const MEMORY_ITEMS: usize = 400;
pub const WORKERS: usize = 4;
pub const LOCAL_WORKERS: usize = 2;
pub const FAIL_TTL: f64 = 600.0;
pub const MISSING_TTL: f64 = 3600.0;
pub const DISK_MAX_FILES: usize = 4000;
pub const DISK_MAX_BYTES: u64 = 256 << 20;
const PRUNE_EVERY_SAVES: usize = 200;
const PRUNE_EVERY_SECONDS: f64 = 3600.0;
const DECODE_FIT: i32 = 2 * MAX_CACHE_PX;
const MAX_RASTER_PIXELS: i64 = 40_000_000;
const FAILURE_SWEEP: usize = 1024;

pub const SPOTIFY_OEMBED: &str = "https://open.spotify.com/oembed?url=";
const FOLDER_COVERS: &[&str] = &[
    "cover.jpg",
    "cover.png",
    "folder.jpg",
    "folder.png",
    "front.jpg",
    "Cover.jpg",
    "Folder.jpg",
    "AlbumArt.jpg",
];

fn re_yt_thumb() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^https?://i\d?\.ytimg\.com/vi(?:_webp)?/[A-Za-z0-9_-]{11}/(?:hq|sd)default\.(?:jpg|webp)(?:\?.*)?$").unwrap()
    })
}

pub fn art_sources(track: &Track, size: i32) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    let art = track.meta_get("art").trim();
    if art.starts_with("http://") || art.starts_with("https://") || art.starts_with("file://") {
        add(art.to_string());
    } else if art.starts_with('/') {
        if let Ok(u) = Url::from_file_path(art) {
            add(u.to_string());
        }
    }
    let spotify = track.spotify_id();
    if let Some(ref sid) = spotify {
        if is_youtube_bridge(Some(track)) {
            add(format!("{SPOTIFY_OEMBED}https://open.spotify.com/track/{sid}"));
        }
    }
    if let Some(vid) = track.youtube_id() {
        if size >= 300 {
            add(format!("https://i.ytimg.com/vi/{vid}/sddefault.jpg"));
        }
        add(format!("https://i.ytimg.com/vi/{vid}/hqdefault.jpg"));
    }
    if let Some(ref sid) = spotify {
        add(format!("{SPOTIFY_OEMBED}https://open.spotify.com/track/{sid}"));
    }
    if let Some(path) = track.local_path() {
        if path.is_absolute() {
            if let Some(s) = path.to_str() {
                add(format!("embedded:{s}"));
            }
            if let Some(folder) = path.parent() {
                for name in FOLDER_COVERS {
                    if let Ok(u) = Url::from_file_path(folder.join(name)) {
                        add(u.to_string());
                    }
                }
            }
        }
    }
    out
}

pub fn is_youtube_thumb(url: &str) -> bool {
    re_yt_thumb().is_match(url)
}

pub fn square_crop_box(width: i32, height: i32, letterboxed: bool) -> (i32, i32, i32, i32) {
    if width <= 0 || height <= 0 {
        return (0, 0, 0, 0);
    }
    if letterboxed {
        let band = height.min(((width as f64) * 9.0 / 16.0).round() as i32);
        let top = (height - band) / 2;
        let side = width.min(band);
        return ((width - side) / 2, top + (band - side) / 2, side, side);
    }
    let side = width.min(height);
    ((width - side) / 2, (height - side) / 2, side, side)
}

pub fn detect_letterbox(
    pixels: &[u8],
    width: i32,
    height: i32,
    rowstride: i32,
    n_channels: i32,
    threshold: u8,
) -> bool {
    if width <= 0 || height <= 0 || n_channels < 3 || (height as f64) < (width as f64) * 0.6 {
        return false;
    }
    let band = (height - ((width as f64) * 9.0 / 16.0).round() as i32) / 2;
    if band < 4 {
        return false;
    }
    let mut rows = Vec::with_capacity(6);
    for f in [0.2_f64, 0.5, 0.8] {
        let r = ((band as f64) * f) as i32;
        rows.push(r.max(0));
    }
    for i in 0..3 {
        rows.push(height - 1 - rows[i]);
    }
    let step = (width / 64).max(1) as usize;
    let mut dark = 0usize;
    let mut total = 0usize;
    for y in rows {
        let base = (y as usize) * (rowstride as usize);
        let mut x = 0usize;
        while x < width as usize {
            let idx = base + x * (n_channels as usize);
            if idx + 2 < pixels.len() {
                total += 1;
                if pixels[idx].max(pixels[idx + 1]).max(pixels[idx + 2]) <= threshold {
                    dark += 1;
                }
            }
            x += step;
        }
    }
    total > 0 && (dark as f64) / (total as f64) >= 0.97
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - (i as f64);
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

pub fn placeholder_colors(key: &str) -> ((f64, f64, f64), (f64, f64, f64)) {
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let hue = (u16::from_be_bytes([digest[0], digest[1]]) as f64) / 65536.0;
    let top = hsv_to_rgb(hue, 0.42, 0.66);
    let bottom = hsv_to_rgb((hue + 0.07) % 1.0, 0.58, 0.36);
    (top, bottom)
}

pub fn cache_file_name(source: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(source.as_bytes());
    format!("{:x}.png", hasher.finalize())
}

pub fn default_cache_dir() -> PathBuf {
    PathBuf::from(xdg_cache_home())
        .join("cliamp-music")
        .join("artwork")
}

// ---------------------------------------------------------------------------
// 代わりの絵 (cairo)

fn draw_glyph(cr: &cairo::Context, kind: &str) {
    let tau = std::f64::consts::TAU;
    let pi = std::f64::consts::PI;
    if kind == "station" {
        cr.arc(0.5, 0.5, 0.1, 0.0, tau);
        let _ = cr.fill();
        cr.set_line_width(0.075);
        cr.set_line_cap(cairo::LineCap::Round);
        for radius in [0.25, 0.42] {
            for start in [-0.7, pi - 0.7] {
                cr.new_sub_path();
                cr.arc(0.5, 0.5, radius, start, start + 1.4);
                let _ = cr.stroke();
            }
        }
        return;
    }
    if kind == "artist" {
        cr.arc(0.5, 0.33, 0.19, 0.0, tau);
        let _ = cr.fill();
        cr.move_to(0.12, 0.95);
        cr.curve_to(0.12, 0.66, 0.33, 0.57, 0.5, 0.57);
        cr.curve_to(0.67, 0.57, 0.88, 0.66, 0.88, 0.95);
        cr.close_path();
        let _ = cr.fill();
        return;
    }
    let head = |cx: f64, cy: f64| {
        let _ = cr.save();
        cr.translate(cx, cy);
        cr.rotate(-0.38);
        cr.scale(0.17, 0.12);
        cr.arc(0.0, 0.0, 1.0, 0.0, tau);
        let _ = cr.restore();
        let _ = cr.fill();
    };
    if kind == "playlist" {
        head(0.27, 0.8);
        head(0.74, 0.72);
        cr.rectangle(0.385, 0.2, 0.065, 0.6);
        cr.rectangle(0.855, 0.12, 0.065, 0.6);
        let _ = cr.fill();
        cr.move_to(0.385, 0.2);
        cr.line_to(0.92, 0.1);
        cr.line_to(0.92, 0.24);
        cr.line_to(0.385, 0.34);
        cr.close_path();
        let _ = cr.fill();
        return;
    }
    head(0.38, 0.78);
    cr.rectangle(0.5, 0.12, 0.07, 0.66);
    let _ = cr.fill();
    cr.move_to(0.5, 0.1);
    cr.curve_to(0.58, 0.22, 0.86, 0.3, 0.8, 0.58);
    cr.curve_to(0.76, 0.44, 0.68, 0.38, 0.57, 0.36);
    cr.line_to(0.5, 0.36);
    cr.close_path();
    let _ = cr.fill();
}

pub fn draw_placeholder_texture(key: &str, size: i32, kind: &str) -> gdk::Texture {
    let size = size.max(1);
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size, size)
        .expect("cairo surface");
    {
        let cr = cairo::Context::new(&surface).expect("cairo context");
        let (top, bottom) = placeholder_colors(key);
        let grad = cairo::LinearGradient::new(0.0, 0.0, size as f64, size as f64);
        grad.add_color_stop_rgb(0.0, top.0, top.1, top.2);
        grad.add_color_stop_rgb(1.0, bottom.0, bottom.1, bottom.2);
        let _ = cr.set_source(&grad);
        let _ = cr.paint();
        let glyph = (size as f64) * if kind != "station" { 0.40 } else { 0.46 };
        cr.translate(((size as f64) - glyph) / 2.0, ((size as f64) - glyph) / 2.0);
        cr.scale(glyph, glyph);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.88);
        draw_glyph(&cr, kind);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface
        .data()
        .map(|d| d.to_vec())
        .unwrap_or_else(|_| vec![0u8; stride * (size as usize)]);
    let fmt = if cfg!(target_endian = "little") {
        gdk::MemoryFormat::B8g8r8a8Premultiplied
    } else {
        gdk::MemoryFormat::A8r8g8b8Premultiplied
    };
    gdk::MemoryTexture::new(size, size, fmt, &glib::Bytes::from(&data), stride).upcast()
}

#[derive(Clone)]
struct PixelData {
    width: i32,
    height: i32,
    stride: usize,
    has_alpha: bool,
    bytes: Vec<u8>,
}

fn pixels_of(pixbuf: &gdk_pixbuf::Pixbuf) -> PixelData {
    let bytes = unsafe { pixbuf.pixels().to_vec() };
    PixelData {
        width: pixbuf.width(),
        height: pixbuf.height(),
        stride: pixbuf.rowstride() as usize,
        has_alpha: pixbuf.has_alpha(),
        bytes,
    }
}

fn texture_from_pixels(p: PixelData) -> gdk::Texture {
    let fmt = if p.has_alpha {
        gdk::MemoryFormat::R8g8b8a8
    } else {
        gdk::MemoryFormat::R8g8b8
    };
    gdk::MemoryTexture::new(
        p.width,
        p.height,
        fmt,
        &glib::Bytes::from(&p.bytes),
        p.stride,
    )
    .upcast()
}

pub fn embedded_art(path: &Path) -> Option<Vec<u8>> {
    let tagged = Probe::open(path).ok()?.read().ok()?;
    let mut best: Option<(u8, Vec<u8>)> = None;
    for tag in tagged.tags() {
        for pic in tag.pictures() {
            let prio = if pic.pic_type() == PictureType::CoverFront {
                0
            } else {
                1
            };
            if best.as_ref().map(|(p, _)| prio < *p).unwrap_or(true) {
                best = Some((prio, pic.data().to_vec()));
            }
        }
    }
    best.map(|(_, d)| d)
}

pub fn decode_image(data: &[u8], fit: i32) -> Result<gdk_pixbuf::Pixbuf, String> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    let refused = Rc::new(RefCell::new(None::<(i32, i32)>));
    let refused_cb = Rc::clone(&refused);
    loader.connect_size_prepared(move |ldr, width, height| {
        if width <= 0 || height <= 0 {
            return;
        }
        let scalable = ldr.format().map(|f| f.is_scalable()).unwrap_or(false);
        if !scalable && (width as i64) * (height as i64) > MAX_RASTER_PIXELS {
            *refused_cb.borrow_mut() = Some((width, height));
            ldr.set_size(0, 0);
            return;
        }
        if width.max(height) > fit {
            let scale = (fit as f64) / (width.max(height) as f64);
            ldr.set_size(
                ((width as f64) * scale).round().max(1.0) as i32,
                ((height as f64) * scale).round().max(1.0) as i32,
            );
        }
    });
    if let Err(e) = loader.write(data).and_then(|_| loader.close()) {
        let _ = loader.close();
        if let Some((w, h)) = *refused.borrow() {
            return Err(format!("画像が大きすぎます ({w}x{h})"));
        }
        return Err(format!("画像を読めません: {e}"));
    }
    let pixbuf = loader
        .pixbuf()
        .ok_or_else(|| "画像を読めません".to_string())?;
    Ok(pixbuf.apply_embedded_orientation().unwrap_or(pixbuf))
}

fn is_four_by_three(width: i32, height: i32) -> bool {
    width > 0 && height > 0 && (width * 3 - height * 4).abs() <= (width / 100).max(2)
}

pub fn square_pixbuf(
    pixbuf: &gdk_pixbuf::Pixbuf,
    letterbox_candidate: bool,
    max_px: i32,
) -> Option<gdk_pixbuf::Pixbuf> {
    let w = pixbuf.width();
    let h = pixbuf.height();
    let letterboxed = if letterbox_candidate || is_four_by_three(w, h) {
        let px = unsafe { pixbuf.pixels() };
        detect_letterbox(px, w, h, pixbuf.rowstride(), pixbuf.n_channels(), 24)
    } else {
        false
    };
    let (x, y, side, _) = square_crop_box(w, h, letterboxed);
    if side <= 0 {
        return None;
    }
    let sub = pixbuf.new_subpixbuf(x, y, side, side);
    let target = side.min(max_px);
    if target != side {
        sub.scale_simple(target, target, gdk_pixbuf::InterpType::Hyper)
    } else {
        sub.copy()
    }
}

fn fetch_bytes(url: &str) -> Result<Vec<u8>, (u16, String)> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs_f64(TIMEOUT))
        .build();
    let started = monotonic_secs();
    let resp = agent
        .get(url)
        .set("User-Agent", &format!("cliamp-music/{VERSION}"))
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => (code, format!("HTTP {code}")),
            ureq::Error::Transport(t) => (0, t.to_string()),
        })?;
    let mut reader = resp.into_reader();
    let mut out = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        if monotonic_secs() - started > FETCH_DEADLINE {
            return Err((0, format!("時間内に取れませんでした: {url}")));
        }
        let n = reader.read(&mut buf).map_err(|e| (0, e.to_string()))?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > MAX_BYTES {
            return Err((0, format!("画像が大きすぎます: {url}")));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// ArtworkLoader

#[derive(Clone)]
pub struct Handle {
    cancelled: Arc<AtomicBool>,
}

impl Handle {
    fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Clone)]
pub enum ArtSubject {
    Track(Track),
    Url(String),
    Placeholder { key: String, kind: String },
}

type ArtCb = Box<dyn FnOnce(gdk::Texture) + 'static>;

struct PendingJob {
    key: String,
    size: i32,
    kind: String,
    sources: Vec<String>,
    waiters: Vec<(Handle, ArtCb)>,
}

struct WorkerQueue {
    stack: Mutex<Vec<Box<dyn FnOnce() + Send + 'static>>>,
    cvar: Condvar,
    threads: Mutex<usize>,
    limit: usize,
    name: &'static str,
}

impl WorkerQueue {
    fn new(limit: usize, name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            stack: Mutex::new(Vec::new()),
            cvar: Condvar::new(),
            threads: Mutex::new(0),
            limit,
            name,
        })
    }

    fn push(self: &Arc<Self>, task: Box<dyn FnOnce() + Send + 'static>) {
        {
            let mut st = self.stack.lock().unwrap();
            st.push(task);
        }
        self.cvar.notify_one();
        let mut count = self.threads.lock().unwrap();
        if *count < self.limit {
            *count += 1;
            let q = Arc::clone(self);
            let _ = thread::Builder::new().name(self.name.to_string()).spawn(move || {
                loop {
                    let job = {
                        let mut st = q.stack.lock().unwrap();
                        if st.is_empty() {
                            let (g, res) = q
                                .cvar
                                .wait_timeout(st, Duration::from_secs(30))
                                .unwrap();
                            st = g;
                            if st.is_empty() && res.timed_out() {
                                break;
                            }
                        }
                        st.pop()
                    };
                    if let Some(f) = job {
                        f();
                    }
                }
                let mut c = q.threads.lock().unwrap();
                *c = c.saturating_sub(1);
            });
        }
    }
}

struct SharedDisk {
    cache_dir: PathBuf,
    missing: Mutex<HashMap<String, f64>>,
    prune_lock: Mutex<()>,
    save_state: Mutex<(usize, f64)>,
}

struct LoaderInner {
    disk: Arc<SharedDisk>,
    memory: HashMap<(String, i32, String), gdk::Texture>,
    memory_order: VecDeque<(String, i32, String)>,
    pending: HashMap<(String, i32), Rc<RefCell<PendingJob>>>,
    failed: HashMap<String, f64>,
    local_q: Arc<WorkerQueue>,
    net_q: Arc<WorkerQueue>,
    pruned: bool,
}

#[derive(Clone)]
pub struct ArtworkLoader {
    inner: Rc<RefCell<LoaderInner>>,
}

impl ArtworkLoader {
    pub fn new(cache_dir: Option<PathBuf>) -> Self {
        let dir = cache_dir.unwrap_or_else(default_cache_dir);
        Self {
            inner: Rc::new(RefCell::new(LoaderInner {
                disk: Arc::new(SharedDisk {
                    cache_dir: dir,
                    missing: Mutex::new(HashMap::new()),
                    prune_lock: Mutex::new(()),
                    save_state: Mutex::new((0, monotonic_secs())),
                }),
                memory: HashMap::new(),
                memory_order: VecDeque::new(),
                pending: HashMap::new(),
                failed: HashMap::new(),
                local_q: WorkerQueue::new(LOCAL_WORKERS, "cliamp-artwork"),
                net_q: WorkerQueue::new(WORKERS, "cliamp-artwork-net"),
                pruned: false,
            })),
        }
    }

    pub fn request<F: FnOnce(gdk::Texture) + 'static>(
        &self,
        subject: ArtSubject,
        size: i32,
        callback: F,
    ) -> Handle {
        let size = size.max(1);
        let handle = Handle::new();
        let (key, sources, kind, is_placeholder) = match subject {
            ArtSubject::Placeholder { key, kind } => (key, Vec::new(), kind, true),
            ArtSubject::Track(t) => {
                let k = track_key(Some(&t));
                let s = art_sources(&t, size);
                let kind = if t.live { "station" } else { "track" }.to_string();
                (k, s, kind, false)
            }
            ArtSubject::Url(u) => {
                if u.is_empty() {
                    (String::new(), Vec::new(), "track".to_string(), false)
                } else {
                    let src = if u.starts_with('/') {
                        Url::from_file_path(&u)
                            .map(|x| x.to_string())
                            .unwrap_or_else(|_| u.clone())
                    } else {
                        u.clone()
                    };
                    (u, vec![src], "track".to_string(), false)
                }
            }
        };

        if is_placeholder {
            let tex = self.placeholder(&key, size, &kind);
            self.soon(handle.clone(), Box::new(callback), tex);
            return handle;
        }

        if let Some(cached) = self.memory_get(&(key.clone(), size, String::new())) {
            self.soon(handle.clone(), Box::new(callback), cached);
            return handle;
        }

        let is_failed = self
            .inner
            .borrow()
            .failed
            .get(&key)
            .map(|&until| until > monotonic_secs())
            .unwrap_or(false);
        if sources.is_empty() || is_failed {
            let tex = self.placeholder(&key, size, &kind);
            self.soon(handle.clone(), Box::new(callback), tex);
            return handle;
        }

        let job_rc = {
            let mut b = self.inner.borrow_mut();
            if let Some(existing) = b.pending.get(&(key.clone(), size)) {
                existing.borrow_mut().waiters.push((handle.clone(), Box::new(callback)));
                return handle;
            }
            let job = Rc::new(RefCell::new(PendingJob {
                key: key.clone(),
                size,
                kind,
                sources,
                waiters: vec![(handle.clone(), Box::new(callback))],
            }));
            b.pending.insert((key, size), Rc::clone(&job));
            job
        };
        self.enqueue_local(job_rc);
        handle
    }

    pub fn placeholder(&self, key: &str, size: i32, kind: &str) -> gdk::Texture {
        let size = size.max(1);
        let mkey = (format!("placeholder:{key}"), size, kind.to_string());
        if let Some(tex) = self.memory_get(&mkey) {
            return tex;
        }
        let tex = draw_placeholder_texture(key, size, kind);
        self.memory_put(mkey, tex.clone());
        tex
    }

    pub fn clear_memory(&self) {
        let mut b = self.inner.borrow_mut();
        b.memory.clear();
        b.memory_order.clear();
        b.failed.clear();
    }

    fn soon(&self, handle: Handle, cb: ArtCb, tex: gdk::Texture) {
        glib::idle_add_local_once(move || {
            if !handle.is_cancelled() {
                cb(tex);
            }
        });
    }

    fn memory_get(&self, key: &(String, i32, String)) -> Option<gdk::Texture> {
        let mut b = self.inner.borrow_mut();
        let tex = b.memory.get(key).cloned()?;
        b.memory_order.retain(|k| k != key);
        b.memory_order.push_back(key.clone());
        Some(tex)
    }

    fn memory_put(&self, key: (String, i32, String), tex: gdk::Texture) {
        let mut b = self.inner.borrow_mut();
        b.memory.insert(key.clone(), tex);
        b.memory_order.retain(|k| k != &key);
        b.memory_order.push_back(key);
        while b.memory_order.len() > MEMORY_ITEMS {
            if let Some(old) = b.memory_order.pop_front() {
                b.memory.remove(&old);
            }
        }
    }

    fn enqueue_local(&self, job: Rc<RefCell<PendingJob>>) {
        let (sources, size, cancels, disk, local_q, net_q, need_prune) = {
            let mut b = self.inner.borrow_mut();
            let j = job.borrow();
            let cancels: Vec<Arc<AtomicBool>> = j
                .waiters
                .iter()
                .map(|(h, _)| Arc::clone(&h.cancelled))
                .collect();
            let need_prune = !b.pruned;
            b.pruned = true;
            (
                j.sources.clone(),
                j.size,
                cancels,
                Arc::clone(&b.disk),
                Arc::clone(&b.local_q),
                Arc::clone(&b.net_q),
                need_prune,
            )
        };

        if need_prune {
            let d = Arc::clone(&disk);
            local_q.push(Box::new(move || prune_disk(&d)));
        }

        let weak_loader = Rc::downgrade(&self.inner);
        struct SendHolder {
            loader: std::rc::Weak<RefCell<LoaderInner>>,
            job: std::rc::Weak<RefCell<PendingJob>>,
        }
        unsafe impl Send for SendHolder {}
        let holder = SendHolder {
            loader: weak_loader,
            job: Rc::downgrade(&job),
        };
        let local_q_for_prune = Arc::clone(&local_q);

        local_q.push(Box::new(move || {
            let h = holder;
            if cancels.iter().all(|c| c.load(Ordering::SeqCst)) {
                glib::idle_add_once(move || {
                    let h = h;
                    finish_job(h.loader, h.job, None, true)
                });
                return;
            }
            match load_local(&disk, &sources, size) {
                LocalResult::Pixels(px) => {
                    glib::idle_add_once(move || {
                        let h = h;
                        finish_job(h.loader, h.job, Some(px), false)
                    });
                }
                LocalResult::None => {
                    glib::idle_add_once(move || {
                        let h = h;
                        finish_job(h.loader, h.job, None, false)
                    });
                }
                LocalResult::NetworkFrom(start) => {
                    let net_sources = sources[start..].to_vec();
                    net_q.push(Box::new(move || {
                        let h = h;
                        if cancels.iter().all(|c| c.load(Ordering::SeqCst)) {
                            glib::idle_add_once(move || {
                                let h = h;
                                finish_job(h.loader, h.job, None, true)
                            });
                            return;
                        }
                        let px = load_network(&disk, &net_sources, size, &local_q_for_prune);
                        glib::idle_add_once(move || {
                            let h = h;
                            finish_job(h.loader, h.job, px, false)
                        });
                    }));
                }
            }
        }));
    }
}

fn finish_job(
    loader_weak: std::rc::Weak<RefCell<LoaderInner>>,
    job_weak: std::rc::Weak<RefCell<PendingJob>>,
    pixels: Option<PixelData>,
    skipped: bool,
) {
    let (Some(loader_rc), Some(job_rc)) = (loader_weak.upgrade(), job_weak.upgrade()) else {
        return;
    };
    let loader = ArtworkLoader { inner: loader_rc };
    let live: Vec<(Handle, ArtCb)> = {
        let mut j = job_rc.borrow_mut();
        std::mem::take(&mut j.waiters)
            .into_iter()
            .filter(|(h, _)| !h.is_cancelled())
            .collect()
    };
    if skipped && !live.is_empty() {
        job_rc.borrow_mut().waiters = live;
        loader.enqueue_local(job_rc);
        return;
    }
    let (key, size, kind) = {
        let j = job_rc.borrow();
        (j.key.clone(), j.size, j.kind.clone())
    };
    {
        let mut b = loader.inner.borrow_mut();
        if let Some(cur) = b.pending.get(&(key.clone(), size)) {
            if Rc::ptr_eq(cur, &job_rc) {
                b.pending.remove(&(key.clone(), size));
            }
        }
    }
    if skipped {
        return;
    }
    let texture = match pixels {
        Some(px) => {
            let tex = texture_from_pixels(px);
            loader.memory_put((key, size, String::new()), tex.clone());
            tex
        }
        None => {
            {
                let mut b = loader.inner.borrow_mut();
                let now = monotonic_secs();
                b.failed.insert(key.clone(), now + FAIL_TTL);
                if b.failed.len() > FAILURE_SWEEP {
                    b.failed.retain(|_, until| *until > now);
                }
            }
            loader.placeholder(&key, size, &kind)
        }
    };
    for (_, cb) in live {
        cb(texture.clone());
    }
}

enum LocalResult {
    Pixels(PixelData),
    NetworkFrom(usize),
    None,
}

fn sized_pixels(pixbuf: &gdk_pixbuf::Pixbuf, size: i32) -> PixelData {
    if pixbuf.width() > size {
        if let Some(scaled) = pixbuf.scale_simple(size, size, gdk_pixbuf::InterpType::Hyper) {
            return pixels_of(&scaled);
        }
    }
    pixels_of(pixbuf)
}

fn read_cache(disk: &SharedDisk, source: &str) -> Option<gdk_pixbuf::Pixbuf> {
    let path = disk.cache_dir.join(cache_file_name(source));
    if !path.exists() {
        return None;
    }
    match gdk_pixbuf::Pixbuf::from_file(&path) {
        Ok(pb) => Some(pb),
        Err(_) => {
            let _ = fs::remove_file(&path);
            None
        }
    }
}

fn is_missing(disk: &SharedDisk, source: &str) -> bool {
    disk.missing
        .lock()
        .unwrap()
        .get(source)
        .map(|&until| until > monotonic_secs())
        .unwrap_or(false)
}

fn mark_missing(disk: &SharedDisk, source: &str, ttl: f64) {
    let mut map = disk.missing.lock().unwrap();
    let now = monotonic_secs();
    map.insert(source.to_string(), now + ttl);
    if map.len() > FAILURE_SWEEP {
        map.retain(|_, until| *until > now);
    }
}

fn load_local_source(source: &str) -> Option<gdk_pixbuf::Pixbuf> {
    if let Some(path_str) = source.strip_prefix("embedded:") {
        let data = embedded_art(Path::new(path_str))?;
        let pb = decode_image(&data, DECODE_FIT).ok()?;
        return square_pixbuf(&pb, false, MAX_CACHE_PX);
    }
    if source.starts_with("file://") {
        let parsed = Url::parse(source).ok()?;
        let path = percent_decode_str(parsed.path()).decode_utf8_lossy().into_owned();
        let data = fs::read(&path).ok()?;
        let pb = decode_image(&data, DECODE_FIT).ok()?;
        return square_pixbuf(&pb, false, MAX_CACHE_PX);
    }
    None
}

fn load_local(disk: &SharedDisk, sources: &[String], size: i32) -> LocalResult {
    for (i, source) in sources.iter().enumerate() {
        if source.starts_with("embedded:") || source.starts_with("file://") {
            if let Some(pb) = load_local_source(source) {
                return LocalResult::Pixels(sized_pixels(&pb, size));
            }
        } else if is_url(source) {
            if let Some(pb) = read_cache(disk, source) {
                return LocalResult::Pixels(sized_pixels(&pb, size));
            }
            if is_missing(disk, source) {
                continue;
            }
            return LocalResult::NetworkFrom(i);
        }
    }
    LocalResult::None
}

fn load_network(
    disk: &Arc<SharedDisk>,
    sources: &[String],
    size: i32,
    local_q: &Arc<WorkerQueue>,
) -> Option<PixelData> {
    for source in sources {
        if source.starts_with("embedded:") || source.starts_with("file://") {
            if let Some(pb) = load_local_source(source) {
                return Some(sized_pixels(&pb, size));
            }
            continue;
        }
        if !is_url(source) {
            continue;
        }
        if let Some(pb) = read_cache(disk, source) {
            return Some(sized_pixels(&pb, size));
        }
        if is_missing(disk, source) {
            continue;
        }
        let img_bytes = if source.starts_with(SPOTIFY_OEMBED) {
            match fetch_bytes(source) {
                Ok(raw) => {
                    let thumb = serde_json::from_slice::<Value>(&raw)
                        .ok()
                        .and_then(|v| v.get("thumbnail_url").and_then(Value::as_str).map(String::from))
                        .filter(|u| is_url(u));
                    let Some(thumb_url) = thumb else {
                        mark_missing(disk, source, MISSING_TTL);
                        continue;
                    };
                    match fetch_bytes(&thumb_url) {
                        Ok(b) => b,
                        Err((code, _)) => {
                            let ttl = if matches!(code, 403 | 404 | 410) {
                                MISSING_TTL
                            } else {
                                FAIL_TTL
                            };
                            mark_missing(disk, source, ttl);
                            continue;
                        }
                    }
                }
                Err((code, _)) => {
                    let ttl = if matches!(code, 403 | 404 | 410) {
                        MISSING_TTL
                    } else {
                        FAIL_TTL
                    };
                    mark_missing(disk, source, ttl);
                    continue;
                }
            }
        } else {
            match fetch_bytes(source) {
                Ok(b) => b,
                Err((code, _)) => {
                    let ttl = if matches!(code, 403 | 404 | 410) {
                        MISSING_TTL
                    } else {
                        FAIL_TTL
                    };
                    mark_missing(disk, source, ttl);
                    continue;
                }
            }
        };
        let Ok(pb) = decode_image(&img_bytes, DECODE_FIT) else {
            mark_missing(disk, source, FAIL_TTL);
            continue;
        };
        let Some(sq) = square_pixbuf(&pb, is_youtube_thumb(source), MAX_CACHE_PX) else {
            mark_missing(disk, source, FAIL_TTL);
            continue;
        };
        save_cache(disk, &sq, source, local_q);
        return Some(sized_pixels(&sq, size));
    }
    None
}

fn save_cache(
    disk: &Arc<SharedDisk>,
    pixbuf: &gdk_pixbuf::Pixbuf,
    source: &str,
    local_q: &Arc<WorkerQueue>,
) {
    let path = disk.cache_dir.join(cache_file_name(source));
    let _ = fs::create_dir_all(&disk.cache_dir);
    let tmp = disk
        .cache_dir
        .join(format!(".art-{}-{}.png", std::process::id(), monotonic_secs().to_bits()));
    let save_res = if pixbuf.has_alpha() {
        pixbuf.savev(&tmp, "png", &[])
    } else {
        pixbuf.savev(&tmp, "jpeg", &[("quality", "88")])
    };
    match save_res {
        Ok(()) => {
            if let Err(e) = fs::rename(&tmp, &path) {
                let _ = fs::remove_file(&tmp);
                log(&format!("アートワークを保存できません: {e}"));
            }
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            log(&format!("アートワークを保存できません: {e}"));
        }
    }
    let due = {
        let mut st = disk.save_state.lock().unwrap();
        st.0 += 1;
        let now = monotonic_secs();
        if st.0 % PRUNE_EVERY_SAVES == 0 || now - st.1 > PRUNE_EVERY_SECONDS {
            st.1 = now;
            true
        } else {
            false
        }
    };
    if due {
        let d = Arc::clone(disk);
        local_q.push(Box::new(move || prune_disk(&d)));
    }
}

fn prune_disk(disk: &SharedDisk) {
    let Ok(_guard) = disk.prune_lock.try_lock() else {
        return;
    };
    let Ok(rd) = fs::read_dir(&disk.cache_dir) else {
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let mut entries: Vec<(f64, u64, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !name.ends_with(".png") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        if name.starts_with(".art-") {
            if now - mtime > 3600.0 {
                let _ = fs::remove_file(&p);
            }
            continue;
        }
        entries.push((mtime, meta.len(), p));
    }
    let mut total: u64 = entries.iter().map(|(_, s, _)| *s).sum();
    if entries.len() <= DISK_MAX_FILES && total <= DISK_MAX_BYTES {
        return;
    }
    entries.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut count = entries.len();
    for (_, size, path) in entries {
        if count <= DISK_MAX_FILES * 3 / 4 && total <= DISK_MAX_BYTES * 3 / 4 {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            count -= 1;
            total = total.saturating_sub(size);
        }
    }
}
