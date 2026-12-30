//! Appearance and wallpaper page (`appearance`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::UNIX_EPOCH;

use adw::prelude::*;
use glib::clone;

use crate::{accent, chrome, helpers};

pub const BACKGROUND_SCHEMA: &str = ringo_common::schemas::BACKGROUND;
pub const INTERFACE_SCHEMA: &str = ringo_common::schemas::INTERFACE;
pub const GLASS_SCHEMA: &str = ringo_common::schemas::DESKTOP;
pub const GLASS_KEY: &str = "glass-tint";
pub const AUTO_KEY: &str = "appearance-auto";
pub const APP_ICON_STYLE_KEY: &str = "app-icon-style";
pub const WIDGET_STYLE_KEY: &str = "widget-style";
const PULSAR_UUID: &str = ringo_common::schemas::LIQUID_GLASS_UUID;
const PULSAR_SCHEMA: &str = ringo_common::schemas::LIQUID_GLASS;
const WALLPAPER_ASPECT_RATIO: f32 = 16.0 / 9.0;

const IMAGE_SUFFIXES: &[&str] = &[
    "bmp", "gif", "jpeg", "jpg", "jxl", "png", "svg", "tif", "tiff", "webp",
];

#[derive(Clone, Copy, Debug)]
pub struct AppearanceModeDef {
    pub mode: &'static str,
    pub label: &'static str,
}

pub const APPEARANCE_MODES: &[AppearanceModeDef] = &[
    AppearanceModeDef {
        mode: "light",
        label: "ライト",
    },
    AppearanceModeDef {
        mode: "dark",
        label: "ダーク",
    },
    AppearanceModeDef {
        mode: "auto",
        label: "自動",
    },
];

pub const APP_ICON_STYLES: &[AppearanceModeDef] = &[
    AppearanceModeDef {
        mode: ringo_common::icon_style::DEFAULT,
        label: "デフォルト",
    },
    AppearanceModeDef {
        mode: ringo_common::icon_style::PIXEL_ART,
        label: "ピクセルアート",
    },
];

pub const WIDGET_STYLES: &[AppearanceModeDef] = &[
    AppearanceModeDef {
        mode: ringo_common::widget_style::DEFAULT,
        label: "デフォルト",
    },
    AppearanceModeDef {
        mode: ringo_common::widget_style::PIXEL_ART,
        label: "ピクセルアート",
    },
];

const PICTURE_OPTIONS: &[(&str, &str)] = &[
    ("zoom", "画面全体に表示"),
    ("scaled", "画像全体を表示"),
    ("centered", "中央に表示"),
    ("stretched", "画面に合わせて伸縮"),
    ("wallpaper", "タイル状に表示"),
    ("spanned", "複数の画面にまたがって表示"),
];

pub fn appearance_mode(color_scheme: &str, auto: bool) -> &'static str {
    if auto {
        "auto"
    } else if color_scheme == "prefer-dark" {
        "dark"
    } else {
        "light"
    }
}

fn read_pulsar_schema_id(extension: &Path) -> String {
    let Ok(raw) = std::fs::read_to_string(extension.join("metadata.json")) else {
        return PULSAR_SCHEMA.to_string();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return PULSAR_SCHEMA.to_string();
    };
    value
        .get("settings-schema")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| PULSAR_SCHEMA.to_string())
}

fn pulsar_glass_settings_in_dir(extension: &Path) -> Option<(gio::Settings, Vec<String>)> {
    if !extension.is_dir() {
        return None;
    }
    let keys_raw =
        std::fs::read_to_string(extension.join("preferences").join("tint-strength-keys")).ok()?;
    let keys: Vec<String> = keys_raw
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if keys.is_empty() {
        return None;
    }
    let schema_dir = extension.join("schemas");
    let source = gio::SettingsSchemaSource::from_directory(
        &schema_dir,
        gio::SettingsSchemaSource::default().as_ref(),
        false,
    )
    .ok()?;
    let schema_id = read_pulsar_schema_id(extension);
    let schema = source.lookup(&schema_id, false)?;
    if !keys.iter().all(|key| schema.has_key(key)) {
        return None;
    }
    Some((
        gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None),
        keys,
    ))
}

pub(crate) fn pulsar_glass_settings() -> Option<(gio::Settings, Vec<String>)> {
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    for root in dirs {
        let extension = root.join("gnome-shell").join("extensions").join(PULSAR_UUID);
        if let Some(found) = pulsar_glass_settings_in_dir(&extension) {
            return Some(found);
        }
    }
    None
}

fn path_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WallpaperChoice {
    pub name: String,
    pub light: PathBuf,
    pub dark: PathBuf,
}

impl WallpaperChoice {
    pub fn paths(&self) -> Vec<PathBuf> {
        if path_key(&self.light) == path_key(&self.dark) {
            vec![self.light.clone()]
        } else {
            vec![self.light.clone(), self.dark.clone()]
        }
    }

    pub fn matches(&self, path: Option<&Path>) -> bool {
        let Some(p) = path else {
            return false;
        };
        let key = path_key(p);
        self.paths().iter().any(|candidate| path_key(candidate) == key)
    }

    pub fn preview_path(&self, dark: bool) -> &Path {
        if dark {
            &self.dark
        } else {
            &self.light
        }
    }
}

fn path_from_uri(uri: &str) -> Option<PathBuf> {
    if uri.is_empty() {
        return None;
    }
    gio::File::for_uri(uri).path()
}

fn user_backgrounds_dir() -> PathBuf {
    glib::user_data_dir().join("backgrounds")
}

pub fn is_user_wallpaper(path: &Path) -> bool {
    let Ok(resolved) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(parent) = std::fs::canonicalize(user_backgrounds_dir()) else {
        return false;
    };
    match resolved.strip_prefix(&parent) {
        Ok(rel) => !rel.as_os_str().is_empty(),
        Err(_) => false,
    }
}

fn is_image(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            IMAGE_SUFFIXES.contains(&lower.as_str())
        })
}

fn strip_xml_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        if let Some(end) = after.find("-->") {
            rest = &after[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn unescape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let ent = &after[..semi];
            match ent {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    if let Some(ch) = u32::from_str_radix(&ent[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                    {
                        out.push(ch);
                    }
                }
                _ if ent.starts_with('#') => {
                    if let Some(ch) = ent[1..].parse::<u32>().ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(ent);
                    out.push(';');
                }
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn extract_tag_text(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut search = block;
    while let Some(start) = search.find(&open) {
        let after_open = &search[start + open.len()..];
        let next_char = after_open.chars().next();
        if !matches!(next_char, Some('>' | ' ' | '\t' | '\n' | '\r' | '/')) {
            search = after_open;
            continue;
        }
        let gt = after_open.find('>')?;
        if after_open[..gt].ends_with('/') {
            search = &after_open[gt + 1..];
            continue;
        }
        let body_start = &after_open[gt + 1..];
        let end = body_start.find(&close)?;
        return Some(unescape_xml(body_start[..end].trim()));
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawCatalogEntry {
    pub name: Option<String>,
    pub light: String,
    pub dark: String,
}

pub fn parse_wallpaper_catalog_xml(xml: &str) -> Vec<RawCatalogEntry> {
    let cleaned = strip_xml_comments(xml);
    let mut entries = Vec::new();
    let mut rest = cleaned.as_str();
    while let Some(start) = rest.find("<wallpaper") {
        let after = &rest[start + 10..];
        let next_char = after.chars().next();
        if !matches!(next_char, Some('>' | ' ' | '\t' | '\n' | '\r')) {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else {
            break;
        };
        let attrs = &after[..gt];
        let deleted = attrs.to_ascii_lowercase().contains("deleted=\"true\"")
            || attrs.to_ascii_lowercase().contains("deleted='true'");
        let body = &after[gt + 1..];
        let Some(end) = body.find("</wallpaper>") else {
            break;
        };
        let inner = &body[..end];
        rest = &body[end + 12..];
        if deleted {
            continue;
        }
        let Some(light) = extract_tag_text(inner, "filename").filter(|s| !s.is_empty()) else {
            continue;
        };
        let dark = extract_tag_text(inner, "filename-dark")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| light.clone());
        let name = extract_tag_text(inner, "name").filter(|s| !s.is_empty());
        entries.push(RawCatalogEntry { name, light, dark });
    }
    entries
}

fn catalog_choices(data_dirs: &[PathBuf]) -> Vec<WallpaperChoice> {
    let mut choices = Vec::new();
    for data_dir in data_dirs {
        let catalog_dir = data_dir.join("gnome-background-properties");
        if !catalog_dir.is_dir() {
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(&catalog_dir) else {
            continue;
        };
        let mut catalogs: Vec<PathBuf> = read_dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("xml"))
            .collect();
        catalogs.sort();

        for catalog in catalogs {
            let Ok(content) = std::fs::read_to_string(&catalog) else {
                continue;
            };
            let parent = catalog.parent().unwrap_or(&catalog_dir);
            for raw in parse_wallpaper_catalog_xml(&content) {
                let resolve = |value: &str| -> PathBuf {
                    let p = PathBuf::from(value);
                    if p.is_absolute() {
                        p
                    } else {
                        parent.join(p)
                    }
                };
                let mut light = resolve(&raw.light);
                let mut dark = resolve(&raw.dark);
                if !is_image(&light) && is_image(&dark) {
                    light = dark.clone();
                }
                if !is_image(&dark) {
                    dark = light.clone();
                }
                if !is_image(&light) {
                    continue;
                }
                let name = raw.name.unwrap_or_else(|| {
                    light
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Wallpaper")
                        .to_string()
                });
                choices.push(WallpaperChoice { name, light, dark });
            }
        }
    }
    choices
}

fn collect_images_sorted_mtime(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if is_image(&p) {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                files.push((p, mtime));
            }
        }
    }
    files.sort_by(|a, b| b.1.cmp(&a.1));
    files.into_iter().map(|(p, _)| p).collect()
}

pub fn wallpaper_choices(current: Option<&Path>) -> Vec<WallpaperChoice> {
    let user_dir = user_backgrounds_dir();
    let system_dirs = glib::system_data_dirs();
    let mut choices = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    let mut add = |choice: WallpaperChoice| {
        let keys: HashSet<PathBuf> = choice.paths().into_iter().map(|p| path_key(&p)).collect();
        if keys.is_empty() || !keys.is_disjoint(&seen) {
            return;
        }
        seen.extend(keys);
        choices.push(choice);
    };

    if user_dir.is_dir() {
        for raw_path in collect_images_sorted_mtime(&user_dir) {
            let p = path_key(&raw_path);
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Wallpaper")
                .to_string();
            add(WallpaperChoice {
                name,
                light: p.clone(),
                dark: p,
            });
        }
    }

    for choice in catalog_choices(&system_dirs) {
        add(choice);
    }

    for data_dir in &system_dirs {
        let root = data_dir.join("backgrounds");
        if !root.is_dir() {
            continue;
        }
        for p in collect_images_sorted_mtime(&root) {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Wallpaper")
                .to_string();
            add(WallpaperChoice {
                name,
                light: p.clone(),
                dark: p,
            });
        }
    }

    if let Some(cur_path) = current {
        if let Some(pos) = choices.iter().position(|c| c.matches(Some(cur_path))) {
            let item = choices.remove(pos);
            choices.insert(0, item);
        } else {
            let resolved = path_key(cur_path);
            if is_image(&resolved) {
                let name = resolved
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Wallpaper")
                    .to_string();
                choices.insert(
                    0,
                    WallpaperChoice {
                        name,
                        light: resolved.clone(),
                        dark: resolved,
                    },
                );
            }
        }
    }

    choices
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    canonical: PathBuf,
    mtime_ns: u128,
    size: u64,
    width: i32,
    height: i32,
}

struct DecodedImage {
    width: i32,
    height: i32,
    has_alpha: bool,
    bits_per_sample: i32,
    rowstride: i32,
    pixels: Vec<u8>,
}

struct ImageJob {
    key: CacheKey,
    path: PathBuf,
    width: i32,
    height: i32,
    cancelled: Arc<AtomicBool>,
    done: Box<dyn FnOnce(CacheKey, Option<DecodedImage>) + Send>,
}

fn decode_pixbuf_at_scale(path: &Path, width: i32, height: i32) -> Option<DecodedImage> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let (_fmt, src_w, src_h) = gdk_pixbuf::Pixbuf::file_info(path)?;
    if src_w <= 0 || src_h <= 0 {
        return None;
    }
    let src_w64 = i64::from(src_w);
    let src_h64 = i64::from(src_h);
    let w64 = i64::from(width);
    let h64 = i64::from(height);
    let (scaled_w, scaled_h) = if src_w64 * h64 >= src_h64 * w64 {
        let sw = w64.max((src_w64 * h64 + src_h64 - 1) / src_h64);
        (i32::try_from(sw).ok()?, height)
    } else {
        let sh = h64.max((src_h64 * w64 + src_w64 - 1) / src_w64);
        (width, i32::try_from(sh).ok()?)
    };
    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(path, scaled_w, scaled_h, true).ok()?;
    let crop_x = ((pixbuf.width() - width) / 2).max(0);
    let crop_y = ((pixbuf.height() - height) / 2).max(0);
    let crop_w = width.min(pixbuf.width());
    let crop_h = height.min(pixbuf.height());
    if crop_w <= 0 || crop_h <= 0 {
        return None;
    }
    let cropped = pixbuf.new_subpixbuf(crop_x, crop_y, crop_w, crop_h);
    let copied = cropped.copy()?;
    if copied.width() <= 0 || copied.height() <= 0 {
        return None;
    }
    let pixels = copied.read_pixel_bytes().to_vec();
    Some(DecodedImage {
        width: copied.width(),
        height: copied.height(),
        has_alpha: copied.has_alpha(),
        bits_per_sample: copied.bits_per_sample(),
        rowstride: copied.rowstride(),
        pixels,
    })
}

fn image_worker_sender() -> &'static mpsc::Sender<ImageJob> {
    static SENDER: OnceLock<mpsc::Sender<ImageJob>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<ImageJob>();
        let _ = std::thread::Builder::new()
            .name("appearance-image".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if job.cancelled.load(Ordering::Relaxed) {
                        continue;
                    }
                    let decoded = decode_pixbuf_at_scale(&job.path, job.width, job.height);
                    if job.cancelled.load(Ordering::Relaxed) {
                        continue;
                    }
                    (job.done)(job.key, decoded);
                }
            });
        tx
    })
}

struct InflightEntry {
    job_id: u64,
    cancelled: Arc<AtomicBool>,
    waiters: Vec<(glib::WeakRef<gtk::Picture>, u64)>,
}

static NEXT_LOADER_ID: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static IMAGE_LOADERS: RefCell<HashMap<usize, std::rc::Weak<ImageLoader>>> =
        RefCell::new(HashMap::new());
}

struct ImageLoader {
    id: usize,
    max_cache: usize,
    cache: RefCell<HashMap<CacheKey, gtk::gdk::Texture>>,
    cache_order: RefCell<VecDeque<CacheKey>>,
    inflight: RefCell<HashMap<CacheKey, InflightEntry>>,
    tokens: RefCell<HashMap<usize, u64>>,
    token_counter: Cell<u64>,
    job_counter: Cell<u64>,
}

impl ImageLoader {
    fn new(max_cache: usize) -> Rc<Self> {
        let id = NEXT_LOADER_ID.fetch_add(1, Ordering::Relaxed);
        let loader = Rc::new(Self {
            id,
            max_cache,
            cache: RefCell::new(HashMap::new()),
            cache_order: RefCell::new(VecDeque::new()),
            inflight: RefCell::new(HashMap::new()),
            tokens: RefCell::new(HashMap::new()),
            token_counter: Cell::new(0),
            job_counter: Cell::new(0),
        });
        let weak = Rc::downgrade(&loader);
        IMAGE_LOADERS.with(|map| {
            let mut m = map.borrow_mut();
            m.retain(|_, w| w.strong_count() > 0);
            m.insert(id, weak);
        });
        loader
    }

    fn dispatch_complete(id: usize, job_id: u64, key: CacheKey, decoded: Option<DecodedImage>) {
        let maybe_loader = IMAGE_LOADERS.with(|map| {
            let mut m = map.borrow_mut();
            m.retain(|_, w| w.strong_count() > 0);
            m.get(&id).and_then(|w| w.upgrade())
        });
        if let Some(loader) = maybe_loader {
            loader.complete(job_id, key, decoded);
        }
    }

    fn cancel_all(&self) {
        let mut inflight = self.inflight.borrow_mut();
        for (_, entry) in inflight.drain() {
            entry.cancelled.store(true, Ordering::Relaxed);
        }
        self.tokens.borrow_mut().clear();
    }

    fn cache_key(&self, path: &Path, width: i32, height: i32) -> Option<CacheKey> {
        let canonical = path_key(path);
        let meta = std::fs::metadata(&canonical).ok()?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Some(CacheKey {
            canonical,
            mtime_ns,
            size: meta.len(),
            width,
            height,
        })
    }

    fn cache_get(&self, key: &CacheKey) -> Option<gtk::gdk::Texture> {
        let tex = self.cache.borrow().get(key).cloned()?;
        let mut order = self.cache_order.borrow_mut();
        if let Some(pos) = order.iter().position(|k| k == key) {
            order.remove(pos);
        }
        order.push_back(key.clone());
        Some(tex)
    }

    fn clear_cache(&self) {
        self.cache.borrow_mut().clear();
        self.cache_order.borrow_mut().clear();
    }

    fn cache_put(&self, key: CacheKey, texture: gtk::gdk::Texture) {
        let mut cache = self.cache.borrow_mut();
        let mut order = self.cache_order.borrow_mut();
        if let Some(pos) = order.iter().position(|k| k == &key) {
            order.remove(pos);
        }
        cache.insert(key.clone(), texture);
        order.push_back(key);
        while cache.len() > self.max_cache {
            if let Some(oldest) = order.pop_front() {
                cache.remove(&oldest);
            } else {
                break;
            }
        }
    }

    fn request(self: &Rc<Self>, path: Option<&Path>, width: i32, height: i32, target: &gtk::Picture) {
        let next_tok = self.token_counter.get() + 1;
        self.token_counter.set(next_tok);
        let ptr_id = target.as_ptr() as usize;
        self.tokens.borrow_mut().insert(ptr_id, next_tok);

        let Some(path) = path else {
            target.set_paintable(None::<&gtk::gdk::Paintable>);
            return;
        };
        let Some(key) = self.cache_key(path, width, height) else {
            target.set_paintable(None::<&gtk::gdk::Paintable>);
            return;
        };
        if let Some(cached) = self.cache_get(&key) {
            target.set_paintable(Some(&cached));
            return;
        }

        let target_weak = target.downgrade();
        {
            let mut inflight = self.inflight.borrow_mut();
            if let Some(entry) = inflight.get_mut(&key) {
                entry.waiters.push((target_weak, next_tok));
                return;
            }
            let job_id = self.job_counter.get() + 1;
            self.job_counter.set(job_id);
            let cancelled = Arc::new(AtomicBool::new(false));
            inflight.insert(
                key.clone(),
                InflightEntry {
                    job_id,
                    cancelled: Arc::clone(&cancelled),
                    waiters: vec![(target_weak, next_tok)],
                },
            );
            let loader_id = self.id;
            let job = ImageJob {
                key,
                path: path.to_path_buf(),
                width,
                height,
                cancelled,
                done: Box::new(move |done_key, decoded| {
                    glib::MainContext::default().invoke(move || {
                        ImageLoader::dispatch_complete(loader_id, job_id, done_key, decoded);
                    });
                }),
            };
            let _ = image_worker_sender().send(job);
        }
    }

    fn complete(&self, job_id: u64, key: CacheKey, decoded: Option<DecodedImage>) {
        let is_current = self
            .inflight
            .borrow()
            .get(&key)
            .is_some_and(|entry| entry.job_id == job_id);
        if !is_current {
            return;
        }
        let Some(entry) = self.inflight.borrow_mut().remove(&key) else {
            return;
        };
        let texture = decoded.map(|d| {
            let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
                &glib::Bytes::from_owned(d.pixels),
                gdk_pixbuf::Colorspace::Rgb,
                d.has_alpha,
                d.bits_per_sample,
                d.width,
                d.height,
                d.rowstride,
            );
            gtk::gdk::Texture::for_pixbuf(&pixbuf)
        });
        if let Some(tex) = &texture {
            self.cache_put(key, tex.clone());
        }
        let tokens = self.tokens.borrow();
        for (weak_pic, token) in entry.waiters {
            let Some(pic) = weak_pic.upgrade() else {
                continue;
            };
            let ptr_id = pic.as_ptr() as usize;
            if tokens.get(&ptr_id).copied() == Some(token) {
                pic.set_paintable(texture.as_ref());
            }
        }
    }
}

#[derive(Clone)]
struct TileEntry {
    choice: WallpaperChoice,
    button: gtk::Button,
    picture: gtk::Picture,
    check: gtk::Image,
}

struct AppearanceState {
    interface: Option<gio::Settings>,
    background: Option<gio::Settings>,
    desktop: Option<gio::Settings>,
    pulsar_glass: Option<gio::Settings>,
    mode_buttons: RefCell<HashMap<&'static str, gtk::ToggleButton>>,
    mode_labels: RefCell<HashMap<&'static str, gtk::Label>>,
    syncing_mode: Cell<bool>,
    icon_style_buttons: RefCell<HashMap<&'static str, gtk::ToggleButton>>,
    icon_style_labels: RefCell<HashMap<&'static str, gtk::Label>>,
    syncing_icon_style: Cell<bool>,
    widget_style_buttons: RefCell<HashMap<&'static str, gtk::ToggleButton>>,
    widget_style_labels: RefCell<HashMap<&'static str, gtk::Label>>,
    syncing_widget_style: Cell<bool>,
    images_active: Cell<bool>,
    loader: Rc<ImageLoader>,
    current_picture: gtk::Picture,
    current_name: gtk::Label,
    wallpaper_count: gtk::Label,
    flow: gtk::FlowBox,
    tiles: RefCell<Vec<TileEntry>>,
    root_box: gtk::Box,
}

impl AppearanceState {
    fn current_mode(&self) -> &'static str {
        let auto = self
            .desktop
            .as_ref()
            .is_some_and(|d| d.boolean(AUTO_KEY));
        let scheme = self
            .interface
            .as_ref()
            .map(|i| i.string("color-scheme").to_string())
            .unwrap_or_default();
        appearance_mode(&scheme, auto)
    }

    fn sync_mode_buttons(&self) {
        let mode = self.current_mode();
        for (&m, lbl) in self.mode_labels.borrow().iter() {
            if m == mode {
                lbl.add_css_class("active");
            } else {
                lbl.remove_css_class("active");
            }
        }
        let buttons = self.mode_buttons.borrow();
        let Some(button) = buttons.get(mode) else {
            return;
        };
        if button.is_active() {
            return;
        }
        self.syncing_mode.set(true);
        button.set_active(true);
        self.syncing_mode.set(false);
    }

    fn current_icon_style(&self) -> &'static str {
        let Some(desk) = &self.desktop else {
            return ringo_common::icon_style::DEFAULT;
        };
        let has_key = desk
            .settings_schema()
            .is_some_and(|s| s.has_key(APP_ICON_STYLE_KEY));
        if !has_key {
            return ringo_common::icon_style::DEFAULT;
        }
        ringo_common::icon_style::normalize(desk.string(APP_ICON_STYLE_KEY).as_str())
    }

    fn sync_icon_style_buttons(&self) {
        let style = self.current_icon_style();
        for (&s, lbl) in self.icon_style_labels.borrow().iter() {
            if s == style {
                lbl.add_css_class("active");
            } else {
                lbl.remove_css_class("active");
            }
        }
        let buttons = self.icon_style_buttons.borrow();
        let Some(button) = buttons.get(style) else {
            return;
        };
        if button.is_active() {
            return;
        }
        self.syncing_icon_style.set(true);
        button.set_active(true);
        self.syncing_icon_style.set(false);
    }

    fn current_widget_style(&self) -> &'static str {
        let Some(desk) = &self.desktop else {
            return ringo_common::widget_style::DEFAULT;
        };
        let has_key = desk
            .settings_schema()
            .is_some_and(|s| s.has_key(WIDGET_STYLE_KEY));
        if !has_key {
            return ringo_common::widget_style::DEFAULT;
        }
        ringo_common::widget_style::normalize(desk.string(WIDGET_STYLE_KEY).as_str())
    }

    fn sync_widget_style_buttons(&self) {
        let style = self.current_widget_style();
        for (&s, lbl) in self.widget_style_labels.borrow().iter() {
            if s == style {
                lbl.add_css_class("active");
            } else {
                lbl.remove_css_class("active");
            }
        }
        let buttons = self.widget_style_buttons.borrow();
        let Some(button) = buttons.get(style) else {
            return;
        };
        if button.is_active() {
            return;
        }
        self.syncing_widget_style.set(true);
        button.set_active(true);
        self.syncing_widget_style.set(false);
    }

    fn current_path(&self) -> Option<PathBuf> {
        let background = self.background.as_ref()?;
        let dark = self
            .interface
            .as_ref()
            .is_some_and(|i| i.string("color-scheme") == "prefer-dark");
        let primary_key = if dark { "picture-uri-dark" } else { "picture-uri" };
        let other_key = if dark { "picture-uri" } else { "picture-uri-dark" };
        let path = path_from_uri(background.string(primary_key).as_str())
            .filter(|p| is_image(p))
            .or_else(|| path_from_uri(background.string(other_key).as_str()).filter(|p| is_image(p)))?;
        Some(path_key(&path))
    }

    fn set_preview(&self, path: Option<&Path>) {
        match path {
            None => {
                self.loader.request(None, 280, 158, &self.current_picture);
                self.current_picture
                    .set_tooltip_text(Some("壁紙が選ばれていません"));
                self.current_name.set_label("選択されていません");
                self.current_name.set_tooltip_text(None);
            }
            Some(p) => {
                if self.images_active.get() {
                    self.loader
                        .request(Some(p), 280, 158, &self.current_picture);
                }
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                self.current_picture.set_tooltip_text(Some(name));
                self.current_name.set_label(name);
                self.current_name.set_tooltip_text(Some(name));
            }
        }
    }

    fn mark_selected(&self, selected: Option<&Path>) {
        for tile in self.tiles.borrow().iter() {
            let active = tile.choice.matches(selected);
            if active {
                tile.button.add_css_class("selected");
            } else {
                tile.button.remove_css_class("selected");
            }
            tile.check.set_visible(active);
        }
    }

    fn apply_wallpaper(&self, choice: &WallpaperChoice) {
        if !is_image(&choice.light) || !is_image(&choice.dark) {
            return;
        }
        if let Some(bg) = &self.background {
            let light_uri = gio::File::for_path(&choice.light).uri();
            let dark_uri = gio::File::for_path(&choice.dark).uri();
            bg.delay();
            let _ = bg.set_string("picture-uri", &light_uri);
            let _ = bg.set_string("picture-uri-dark", &dark_uri);
            bg.apply();
        }
        let dark = self
            .interface
            .as_ref()
            .is_some_and(|i| i.string("color-scheme") == "prefer-dark");
        let path = choice.preview_path(dark);
        self.set_preview(Some(path));
        self.mark_selected(Some(path));
    }

    fn refresh_wallpaper_tiles(&self) {
        if !self.images_active.get() {
            return;
        }
        let dark = self
            .interface
            .as_ref()
            .is_some_and(|i| i.string("color-scheme") == "prefer-dark");
        for tile in self.tiles.borrow().iter() {
            self.loader
                .request(Some(tile.choice.preview_path(dark)), 128, 72, &tile.picture);
        }
    }

    fn populate_wallpapers(self: &Rc<Self>) {
        self.loader.cancel_all();
        while let Some(child) = self.flow.child_at_index(0) {
            self.flow.remove(&child);
        }
        self.tiles.borrow_mut().clear();

        let current = self.current_path();
        self.set_preview(current.as_deref());

        let choices = wallpaper_choices(current.as_deref());
        let mut new_tiles = Vec::with_capacity(choices.len());
        for choice in choices {
            let selected = choice.matches(current.as_deref());
            let tile = self.build_wallpaper_tile(choice, selected);
            self.flow.append(&tile.button);
            new_tiles.push(tile);
        }
        let count = new_tiles.len();
        *self.tiles.borrow_mut() = new_tiles;
        self.wallpaper_count.set_label(&format!("{count} 枚"));
    }

    fn refresh_images(self: &Rc<Self>) {
        let path = self.current_path();
        if !self.images_active.get() {
            self.set_preview(path.as_deref());
            self.mark_selected(path.as_deref());
            return;
        }
        if let Some(p) = &path {
            let known = self
                .tiles
                .borrow()
                .iter()
                .any(|t| t.choice.matches(Some(p.as_path())));
            if !known {
                self.populate_wallpapers();
                return;
            }
        }
        self.loader.cancel_all();
        self.set_preview(path.as_deref());
        self.refresh_wallpaper_tiles();
        self.mark_selected(path.as_deref());
    }

    fn build_wallpaper_tile(self: &Rc<Self>, choice: WallpaperChoice, selected: bool) -> TileEntry {
        let dark = self
            .interface
            .as_ref()
            .is_some_and(|i| i.string("color-scheme") == "prefer-dark");
        let path = choice.preview_path(dark).to_path_buf();

        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        picture.set_size_request(128, 72);

        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&picture));

        let check = gtk::Image::from_icon_name("object-select-symbolic");
        check.add_css_class("wallpaper-check");
        check.set_halign(gtk::Align::End);
        check.set_valign(gtk::Align::End);
        check.set_margin_end(7);
        check.set_margin_bottom(7);
        check.set_visible(selected);
        overlay.add_overlay(&check);

        let thumbnail = gtk::AspectFrame::new(0.5, 0.5, WALLPAPER_ASPECT_RATIO, false);
        thumbnail.add_css_class("wallpaper-thumbnail");
        thumbnail.set_hexpand(true);
        thumbnail.set_child(Some(&overlay));

        let button = gtk::Button::new();
        button.add_css_class("wallpaper-tile");
        button.set_halign(gtk::Align::Center);
        button.set_size_request(145, 82);
        if selected {
            button.add_css_class("selected");
        }
        button.set_child(Some(&thumbnail));
        button.set_tooltip_text(Some(&choice.name));

        let state_click = Rc::clone(self);
        let choice_click = choice.clone();
        button.connect_clicked(move |_| {
            state_click.apply_wallpaper(&choice_click);
        });

        if self.images_active.get() {
            self.loader.request(Some(&path), 128, 72, &picture);
        }

        if Self::can_delete_wallpaper(&choice) {
            let gesture = gtk::GestureClick::builder().button(3).build();
            gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
            let state_menu = Rc::clone(self);
            let btn_menu = button.clone();
            let choice_menu = choice.clone();
            gesture.connect_pressed(move |g, _n, x, y| {
                if g.current_button() == 3 {
                    state_menu.open_wallpaper_context_menu(&btn_menu, &choice_menu, x, y);
                }
            });
            button.add_controller(gesture);

            let key_ctrl = gtk::EventControllerKey::new();
            let state_key = Rc::clone(self);
            let btn_key = button.clone();
            let choice_key = choice.clone();
            key_ctrl.connect_key_pressed(move |_, keyval, _, mods| {
                let shift_f10 = keyval == gtk::gdk::Key::F10
                    && mods.contains(gtk::gdk::ModifierType::SHIFT_MASK);
                if keyval != gtk::gdk::Key::Menu && !shift_f10 {
                    return glib::Propagation::Proceed;
                }
                state_key.open_wallpaper_context_menu(
                    &btn_key,
                    &choice_key,
                    f64::from(btn_key.width()) / 2.0,
                    f64::from(btn_key.height()) / 2.0,
                );
                glib::Propagation::Stop
            });
            button.add_controller(key_ctrl);
        }

        TileEntry {
            choice,
            button,
            picture,
            check,
        }
    }

    fn can_delete_wallpaper(choice: &WallpaperChoice) -> bool {
        choice.paths().iter().all(|p| is_user_wallpaper(p))
    }

    fn is_wallpaper_in_use(&self, choice: &WallpaperChoice) -> bool {
        let Some(bg) = &self.background else {
            return false;
        };
        for key in ["picture-uri", "picture-uri-dark"] {
            if let Some(p) = path_from_uri(bg.string(key).as_str()) {
                if choice.matches(Some(&p)) {
                    return true;
                }
            }
        }
        false
    }

    fn default_wallpaper() -> Option<WallpaperChoice> {
        let system_dirs = glib::system_data_dirs();
        catalog_choices(&system_dirs)
            .into_iter()
            .find(|c| is_image(&c.light) && is_image(&c.dark))
    }

    fn delete_wallpaper(self: &Rc<Self>, choice: &WallpaperChoice) {
        if !Self::can_delete_wallpaper(choice) {
            return;
        }
        if self.is_wallpaper_in_use(choice) {
            let Some(fallback) = Self::default_wallpaper() else {
                helpers::show_error_for(
                    &self.root_box,
                    "削除できません",
                    "復帰先の壁紙が見つかりません",
                );
                return;
            };
            self.apply_wallpaper(&fallback);
            if self.is_wallpaper_in_use(choice) {
                helpers::show_error_for(
                    &self.root_box,
                    "削除できません",
                    "壁紙の切り替えに失敗しました",
                );
                return;
            }
        }

        for path in choice.paths() {
            if let Err(err) = std::fs::remove_file(&path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    helpers::show_error_for(
                        &self.root_box,
                        "削除できませんでした",
                        &err.to_string(),
                    );
                    break;
                }
            }
        }
        self.populate_wallpapers();
        let cur = self.current_path();
        self.set_preview(cur.as_deref());
    }

    fn open_wallpaper_context_menu(
        self: &Rc<Self>,
        button: &gtk::Button,
        choice: &WallpaperChoice,
        x: f64,
        y: f64,
    ) {
        if !Self::can_delete_wallpaper(choice) {
            return;
        }
        let popover = gtk::Popover::new();
        popover.set_parent(button);
        popover.set_has_arrow(false);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|p| {
            if p.parent().is_some() {
                p.unparent();
            }
        });

        let box_w = app_common::make_box(true, 0, "wallpaper-context-menu");
        let delete_btn = gtk::Button::with_label("削除");
        delete_btn.add_css_class("flat");
        let state_del = Rc::clone(self);
        let choice_del = choice.clone();
        let pop_weak = popover.downgrade();
        delete_btn.connect_clicked(move |_| {
            if let Some(p) = pop_weak.upgrade() {
                if p.parent().is_some() {
                    p.unparent();
                }
            }
            state_del.delete_wallpaper(&choice_del);
        });
        box_w.append(&delete_btn);
        popover.set_child(Some(&box_w));
        popover.popup();
    }

    fn choose_picture(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title("壁紙にする写真を選択").build();
        let image_filter = gtk::FileFilter::new();
        image_filter.set_name(Some("画像"));
        image_filter.add_mime_type("image/*");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&image_filter);
        dialog.set_filters(Some(&filters));

        let root_win = self.root_box.root().and_downcast::<gtk::Window>();
        let state_cb = Rc::clone(self);
        dialog.open(root_win.as_ref(), gio::Cancellable::NONE, move |res| {
            let file = match res {
                Ok(f) => f,
                Err(err) => {
                    if !err.matches(gtk::DialogError::Dismissed) {
                        helpers::show_error_for(
                            &state_cb.root_box,
                            "写真を開けませんでした",
                            err.message(),
                        );
                    }
                    return;
                }
            };
            let Some(source_path) = file.path() else {
                helpers::show_error_for(
                    &state_cb.root_box,
                    "この写真は追加できません",
                    "ローカルの画像ファイルを選んでください",
                );
                return;
            };
            if !is_image(&source_path) {
                helpers::show_error_for(
                    &state_cb.root_box,
                    "この写真は追加できません",
                    "対応している画像形式ではありません",
                );
                return;
            }
            match import_picture(&source_path) {
                Ok(dest) => {
                    let name = dest
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Wallpaper")
                        .to_string();
                    let choice = WallpaperChoice {
                        name,
                        light: dest.clone(),
                        dark: dest,
                    };
                    state_cb.apply_wallpaper(&choice);
                    state_cb.populate_wallpapers();
                }
                Err(err) => {
                    helpers::show_error_for(
                        &state_cb.root_box,
                        "写真を追加できませんでした",
                        &err.to_string(),
                    );
                }
            }
        });
    }
}

fn import_picture(source: &Path) -> std::io::Result<PathBuf> {
    let target_dir = user_backgrounds_dir();
    std::fs::create_dir_all(&target_dir)?;

    let resolved_src = std::fs::canonicalize(source)?;
    if let Ok(resolved_dir) = std::fs::canonicalize(&target_dir) {
        if resolved_src.parent() == Some(resolved_dir.as_path()) {
            return Ok(resolved_src);
        }
    }

    let file_name = resolved_src
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    let stem = resolved_src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let suffix = resolved_src
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();

    let mut destination = target_dir.join(file_name);
    let mut number = 2;
    while destination.exists() {
        destination = target_dir.join(format!("{stem} {number}{suffix}"));
        number += 1;
    }
    std::fs::copy(&resolved_src, &destination)?;
    Ok(path_key(&destination))
}

fn heading(text: &str, css_class: &str) -> gtk::Label {
    app_common::make_label(text, css_class, false, false, false)
}

fn build_glass_slider() -> Option<gtk::Box> {
    let pulsar = pulsar_glass_settings();
    let desktop_glass = helpers::try_settings(GLASS_SCHEMA).filter(|s| {
        s.settings_schema()
            .is_some_and(|schema| schema.has_key(GLASS_KEY))
    });
    if pulsar.is_none() && desktop_glass.is_none() {
        return None;
    }

    let container = app_common::make_box(false, 16, "appearance-row appearance-glass");

    let text_col = app_common::make_box(true, 2, "");
    text_col.set_hexpand(true);
    text_col.set_valign(gtk::Align::Center);
    text_col.append(&heading("透明度", "appearance-row-title"));
    let note = app_common::make_label("", "appearance-glass-note", true, false, false);
    text_col.append(&note);

    let slider_box = app_common::make_box(false, 10, "");
    slider_box.set_valign(gtk::Align::Center);
    let clear = app_common::make_label("透明", "appearance-glass-end", false, false, false);
    let tinted = app_common::make_label("色付き", "appearance-glass-end", false, false, false);

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.05);
    helpers::disable_scale_scroll(&scale);
    scale.set_draw_value(false);
    scale.set_size_request(156, -1);
    scale.set_valign(gtk::Align::Center);
    scale.add_css_class("appearance-glass-scale");
    scale.update_property(&[gtk::accessible::Property::Label("透明度")]);
    slider_box.append(&clear);
    slider_box.append(&scale);
    slider_box.append(&tinted);

    container.append(&text_col);
    container.append(&slider_box);

    if let Some((settings, keys)) = pulsar {
        bind_pulsar_glass(&scale, &note, settings, keys, desktop_glass);
    } else if let Some(glass) = desktop_glass {
        scale.add_mark(0.5, gtk::PositionType::Bottom, None);
        glass.bind(GLASS_KEY, &scale.adjustment(), "value")
            .flags(gio::SettingsBindFlags::DEFAULT)
            .build();
        note.set_text(
            "メニューバー、メニュー、コントロールセンター、通知、Dock、Ringo Spotlight などの透け具合を選びます。",
        );
    }

    Some(container)
}

fn apply_pulsar_glass_value(
    settings: &gio::Settings,
    keys: &[String],
    desktop_glass: Option<&gio::Settings>,
    raw_value: f64,
) -> bool {
    let value = (raw_value * 100.0).round() / 100.0;
    let Some(schema) = settings.settings_schema() else {
        return false;
    };
    let tx = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
    tx.delay();
    for key in keys {
        if tx.set_double(key, value).is_err() {
            tx.revert();
            return false;
        }
    }
    tx.apply();
    if let Some(desktop) = desktop_glass {
        let _ = desktop.set_double(GLASS_KEY, value);
    }
    true
}

fn bind_pulsar_glass(
    scale: &gtk::Scale,
    note: &gtk::Label,
    settings: gio::Settings,
    keys: Vec<String>,
    desktop_glass: Option<gio::Settings>,
) {
    let updating = Rc::new(Cell::new(false));
    let handlers: Rc<RefCell<Vec<glib::SignalHandlerId>>> = Rc::new(RefCell::new(Vec::new()));

    let refresh = {
        let scale = scale.clone();
        let note = note.clone();
        let settings = settings.clone();
        let keys = keys.clone();
        let updating = Rc::clone(&updating);
        move || {
            updating.set(true);
            let values: Vec<f64> = keys.iter().map(|k| settings.double(k)).collect();
            if let Some(&first) = values.first() {
                scale.set_value(first);
                let mixed = values.iter().any(|&v| (v - first).abs() > f64::EPSILON);
                note.set_text(if mixed {
                    "面ごとに設定が異なります。つまみはメニューの値です。動かすとすべての面に反映します。"
                } else {
                    "Ringo Liquid Glass の「色合いの強さ」（Dock・メニューバー等）と同期します。"
                });
            }
            scale.set_sensitive(keys.iter().all(|k| settings.is_writable(k)));
            updating.set(false);
        }
    };

    let refresh_write = refresh.clone();
    let settings_write = settings.clone();
    let keys_write = keys.clone();
    let desktop_write = desktop_glass.clone();
    let updating_write = Rc::clone(&updating);
    scale.connect_value_changed(move |s| {
        if updating_write.get() {
            return;
        }
        if !apply_pulsar_glass_value(
            &settings_write,
            &keys_write,
            desktop_write.as_ref(),
            s.value(),
        ) {
            refresh_write();
        }
    });

    let refresh_watch = refresh.clone();
    let settings_watch = settings.clone();
    let keys_watch = keys.clone();
    let handlers_watch = Rc::clone(&handlers);
    scale.connect_map(move |_| {
        let mut guard = handlers_watch.borrow_mut();
        if !guard.is_empty() {
            return;
        }
        let r1 = refresh_watch.clone();
        let k1 = keys_watch.clone();
        guard.push(settings_watch.connect_changed(None, move |_, key| {
            if k1.iter().any(|k| k == key) {
                r1();
            }
        }));
        let r2 = refresh_watch.clone();
        let k2 = keys_watch.clone();
        guard.push(settings_watch.connect_writable_changed(None, move |_, key| {
            if k2.iter().any(|k| k == key) {
                r2();
            }
        }));
        refresh_watch();
    });

    let settings_unwatch = settings;
    let handlers_unwatch = Rc::clone(&handlers);
    scale.connect_unmap(move |_| {
        for id in handlers_unwatch.borrow_mut().drain(..) {
            settings_unwatch.disconnect(id);
        }
    });

    refresh();
}

const APPEARANCE_APPLY_FALLBACK_BIN: &str = "/run/current-system/sw/bin/ringo-appearance-apply";

fn invoke_appearance_apply(args: &[&str]) -> Result<std::process::Output, String> {
    match std::process::Command::new("ringo-appearance-apply")
        .args(args)
        .output()
    {
        Ok(out) => Ok(out),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::process::Command::new(APPEARANCE_APPLY_FALLBACK_BIN)
                .args(args)
                .output()
                .map_err(|e2| format!("{APPEARANCE_APPLY_FALLBACK_BIN}: {e2}"))
        }
        Err(e) => Err(format!("ringo-appearance-apply: {e}")),
    }
}

fn format_bytes_ja(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.1} KB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MB", b / MIB)
    } else {
        format!("{:.2} GB", b / GIB)
    }
}

pub fn build_appearance_page() -> gtk::Box {
    let interface = helpers::try_settings(INTERFACE_SCHEMA);
    let background = helpers::try_settings(BACKGROUND_SCHEMA);
    let desktop = helpers::try_settings(GLASS_SCHEMA).filter(|d| {
        d.settings_schema()
            .is_some_and(|s| s.has_key(AUTO_KEY))
    });
    let pulsar_glass = pulsar_glass_settings().map(|(s, _)| s);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_vexpand(true);

    let content = app_common::make_box(true, 16, "appearance-page");
    content.set_margin_top(6);
    content.set_margin_bottom(24);
    content.set_margin_start(20);
    content.set_margin_end(20);

    // Unified Appearance card (Mode cards + Accent color + Liquid Glass)
    let appearance_card = app_common::make_box(true, 0, "settings-card appearance-card");

    let mode_row = app_common::make_box(false, 16, "appearance-row appearance-mode-row");
    let mode_title = heading("外観", "appearance-row-title");
    mode_title.set_valign(gtk::Align::Start);
    mode_title.set_margin_top(8);
    mode_title.set_hexpand(true);
    mode_row.append(&mode_title);

    let mode_picker = app_common::make_box(false, 10, "appearance-mode-picker");
    mode_picker.set_homogeneous(true);
    mode_row.append(&mode_picker);
    appearance_card.append(&mode_row);

    let sep1 = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep1.add_css_class("settings-card-sep");
    appearance_card.append(&sep1);

    let accent_row = accent::build_accent_picker(interface.clone(), desktop.clone());
    accent_row.add_css_class("appearance-row");
    appearance_card.append(&accent_row);

    let sep_icons = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep_icons.add_css_class("settings-card-sep");
    appearance_card.append(&sep_icons);

    let icon_style_row = app_common::make_box(false, 16, "appearance-row appearance-icon-style-row");
    let icon_style_text = app_common::make_box(true, 2, "");
    icon_style_text.set_hexpand(true);
    icon_style_text.set_valign(gtk::Align::Center);
    icon_style_text.append(&heading("アプリアイコン", "appearance-row-title"));
    let icon_style_note = app_common::make_label(
        "iPhone 風のアイコンから、現在のアクセントカラーを使った 16bit ピクセルアートなどに切り替えます。",
        "appearance-glass-note",
        true,
        false,
        false,
    );
    icon_style_text.append(&icon_style_note);
    icon_style_row.append(&icon_style_text);

    let icon_style_picker = app_common::make_box(false, 10, "appearance-mode-picker");
    icon_style_picker.set_homogeneous(true);
    icon_style_row.append(&icon_style_picker);
    appearance_card.append(&icon_style_row);

    let sep_widgets = gtk::Separator::new(gtk::Orientation::Horizontal);
    sep_widgets.add_css_class("settings-card-sep");
    appearance_card.append(&sep_widgets);

    let widget_style_row = app_common::make_box(false, 16, "appearance-row appearance-widget-style-row");
    let widget_style_text = app_common::make_box(true, 2, "");
    widget_style_text.set_hexpand(true);
    widget_style_text.set_valign(gtk::Align::Center);
    widget_style_text.append(&heading("ウィジェット", "appearance-row-title"));
    let widget_style_note = app_common::make_label(
        "Liquid Glass のウィジェットから、Mac OS 9 の Platinum ウィンドウとクラシックアイコンをモデルにしたピクセルアートデザインへ切り替えます。",
        "appearance-glass-note",
        true,
        false,
        false,
    );
    widget_style_text.append(&widget_style_note);
    widget_style_row.append(&widget_style_text);

    let widget_style_picker = app_common::make_box(false, 10, "appearance-mode-picker");
    widget_style_picker.set_homogeneous(true);
    widget_style_row.append(&widget_style_picker);
    appearance_card.append(&widget_style_row);

    if let Some(glass) = build_glass_slider() {
        let sep2 = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep2.add_css_class("settings-card-sep");
        appearance_card.append(&sep2);
        appearance_card.append(&glass);
    }
    content.append(&appearance_card);

    // Wallpaper section
    let wp_section = app_common::make_box(true, 10, "");
    let wp_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    wp_header.set_margin_start(10);
    wp_header.set_margin_end(4);
    let wp_title = heading("壁紙", "settings-section-heading");
    wp_header.append(&wp_title);
    let wallpaper_count = app_common::make_label("", "wallpaper-count", false, false, false);
    wallpaper_count.set_hexpand(true);
    wallpaper_count.set_valign(gtk::Align::Center);
    wp_header.append(&wallpaper_count);
    let add_button = gtk::Button::with_label("写真を追加…");
    add_button.add_css_class("wallpaper-add-button");
    add_button.set_tooltip_text(Some("画像ファイルを壁紙へ追加"));
    wp_header.append(&add_button);
    wp_section.append(&wp_header);

    let summary_card = app_common::make_box(false, 16, "settings-card wallpaper-summary-card");
    let frame = app_common::make_box(true, 0, "wallpaper-current-frame");
    frame.set_hexpand(false);
    frame.set_hexpand_set(true);
    frame.set_valign(gtk::Align::Center);
    let current_picture = gtk::Picture::new();
    current_picture.set_content_fit(gtk::ContentFit::Cover);
    current_picture.set_can_shrink(true);
    current_picture.set_hexpand(false);
    current_picture.set_size_request(240, 135);
    frame.append(&current_picture);
    summary_card.append(&frame);

    let details = app_common::make_box(true, 6, "wallpaper-details");
    details.set_hexpand(true);
    details.set_valign(gtk::Align::Center);
    details.append(&heading("現在の壁紙", "wallpaper-current-title"));

    let current_name =
        app_common::make_label("選択されていません", "wallpaper-current-name", false, false, false);
    current_name.set_ellipsize(pango::EllipsizeMode::Middle);
    current_name.set_max_width_chars(26);
    details.append(&current_name);

    let opt_label = heading("表示方法", "wallpaper-options-title");
    opt_label.set_margin_top(6);
    details.append(&opt_label);
    let labels: Vec<&str> = PICTURE_OPTIONS.iter().map(|(_, l)| *l).collect();
    let dropdown = gtk::DropDown::from_strings(&labels);
    dropdown.set_hexpand(true);
    if let Some(bg) = &background {
        let cur = bg.string("picture-options");
        if let Some(idx) = PICTURE_OPTIONS.iter().position(|(v, _)| *v == cur.as_str()) {
            dropdown.set_selected(idx as u32);
        }
        let bg_cb = bg.clone();
        dropdown.connect_selected_notify(move |combo| {
            let idx = combo.selected() as usize;
            if let Some(&(val, _)) = PICTURE_OPTIONS.get(idx) {
                let _ = bg_cb.set_string("picture-options", val);
            }
        });
    } else {
        dropdown.set_sensitive(false);
    }
    details.append(&dropdown);
    summary_card.append(&details);
    wp_section.append(&summary_card);

    let grid_title = heading("壁紙を選択", "settings-section-heading");
    grid_title.set_margin_start(10);
    grid_title.set_margin_top(6);
    wp_section.append(&grid_title);

    let flow = gtk::FlowBox::new();
    flow.add_css_class("wallpaper-grid");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_min_children_per_line(3);
    flow.set_max_children_per_line(4);
    flow.set_column_spacing(10);
    flow.set_row_spacing(10);
    wp_section.append(&flow);
    content.append(&wp_section);

    // Cache management section (bottom of Appearance tab)
    let cache_section = app_common::make_box(true, 10, "");
    cache_section.set_margin_top(6);
    let cache_heading = heading("キャッシュ", "settings-section-heading");
    cache_heading.set_margin_start(10);
    cache_section.append(&cache_heading);

    let cache_card = app_common::make_box(false, 12, "settings-card appearance-row");
    let cache_text = app_common::make_box(true, 3, "");
    cache_text.set_hexpand(true);
    cache_text.set_valign(gtk::Align::Center);
    cache_text.append(&app_common::make_label(
        "外観キャッシュ",
        "appearance-row-title",
        false,
        false,
        false,
    ));
    let cache_status_label = app_common::make_label(
        "生成済みのカラーやアイコンのキャッシュを削除し、現在の外観を再構築します",
        "dim-label",
        true,
        false,
        false,
    );
    cache_status_label.set_xalign(0.0);
    cache_text.append(&cache_status_label);
    cache_card.append(&cache_text);

    let clear_cache_btn = gtk::Button::with_label("外観に関係するキャッシュデータを削除");
    clear_cache_btn.add_css_class("destructive-action");
    clear_cache_btn.set_valign(gtk::Align::Center);
    cache_card.append(&clear_cache_btn);
    cache_section.append(&cache_card);
    content.append(&cache_section);

    let clamp = adw::Clamp::builder()
        .maximum_size(680)
        .tightening_threshold(540)
        .child(&content)
        .build();

    let scroller = gtk::ScrolledWindow::new();
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(&clamp));
    root.append(&scroller);

    let state = Rc::new(AppearanceState {
        interface: interface.clone(),
        background: background.clone(),
        desktop: desktop.clone(),
        pulsar_glass: pulsar_glass.clone(),
        mode_buttons: RefCell::new(HashMap::new()),
        mode_labels: RefCell::new(HashMap::new()),
        syncing_mode: Cell::new(false),
        icon_style_buttons: RefCell::new(HashMap::new()),
        icon_style_labels: RefCell::new(HashMap::new()),
        syncing_icon_style: Cell::new(false),
        widget_style_buttons: RefCell::new(HashMap::new()),
        widget_style_labels: RefCell::new(HashMap::new()),
        syncing_widget_style: Cell::new(false),
        images_active: Cell::new(false),
        loader: ImageLoader::new(96),
        current_picture,
        current_name,
        wallpaper_count,
        flow,
        tiles: RefCell::new(Vec::new()),
        root_box: root.clone(),
    });

    // Mode cards with miniature macOS desktop previews
    let current = state.current_mode();
    let mut first_btn: Option<gtk::ToggleButton> = None;
    for def in APPEARANCE_MODES {
        let preview = chrome::build_appearance_mode_preview(def.mode);
        let button = gtk::ToggleButton::new();
        button.add_css_class("appearance-mode-card");
        button.set_child(Some(&preview));
        button.set_tooltip_text(Some(def.label));
        button.update_property(&[gtk::accessible::Property::Label(def.label)]);
        if let Some(first) = &first_btn {
            button.set_group(Some(first));
        } else {
            first_btn = Some(button.clone());
        }
        button.set_active(def.mode == current);

        let lbl = app_common::make_label(def.label, "appearance-mode-label", false, false, false);
        lbl.set_xalign(0.5);
        if def.mode == current {
            lbl.add_css_class("active");
        }

        let item = app_common::make_box(true, 5, "appearance-mode-item");
        item.append(&button);
        item.append(&lbl);

        let state_mode = Rc::clone(&state);
        let mode_key = def.mode;
        button.connect_toggled(move |btn| {
            if !btn.is_active() || state_mode.syncing_mode.get() {
                return;
            }
            for (&m, label) in state_mode.mode_labels.borrow().iter() {
                if m == mode_key {
                    label.add_css_class("active");
                } else {
                    label.remove_css_class("active");
                }
            }
            if mode_key == "auto" {
                if let Some(d) = &state_mode.desktop {
                    if !d.boolean(AUTO_KEY) {
                        let _ = d.set_boolean(AUTO_KEY, true);
                    }
                }
                return;
            }
            if let Some(d) = &state_mode.desktop {
                if d.boolean(AUTO_KEY) {
                    let _ = d.set_boolean(AUTO_KEY, false);
                }
            }
            if let Some(iface) = &state_mode.interface {
                let target = if mode_key == "dark" {
                    "prefer-dark"
                } else {
                    "prefer-light"
                };
                if iface.string("color-scheme") != target {
                    let _ = iface.set_string("color-scheme", target);
                }
            }
        });
        state.mode_buttons.borrow_mut().insert(def.mode, button);
        state.mode_labels.borrow_mut().insert(def.mode, lbl);
        mode_picker.append(&item);
    }

    if state.desktop.is_none() {
        if let Some(auto_btn) = state.mode_buttons.borrow().get("auto") {
            auto_btn.set_sensitive(false);
            auto_btn.set_tooltip_text(Some(
                "Ringo デスクトップ (org.ringo.shell.extensions.desktop) の設定が見つからないため使えません",
            ));
        }
    }

    // App icon style cards (default iPhone-style / accent-colored 16-bit pixel art)
    let has_icon_style_key = state.desktop.as_ref().is_some_and(|d| {
        d.settings_schema()
            .is_some_and(|s| s.has_key(APP_ICON_STYLE_KEY))
    });
    let current_icon_style = state.current_icon_style();
    let mut first_icon_btn: Option<gtk::ToggleButton> = None;
    let mut pixel_preview_area: Option<gtk::DrawingArea> = None;
    let resolve_preview_accent = {
        let iface = interface.clone();
        let desk = desktop.clone();
        move || -> [u8; 3] {
            let dark = iface
                .as_ref()
                .is_some_and(|i| i.string("color-scheme") == "prefer-dark");
            let choice = desk
                .as_ref()
                .filter(|d| d.settings_schema().is_some_and(|s| s.has_key(accent::CUSTOM_KEY)))
                .map(|d| d.string(accent::CUSTOM_KEY).to_string())
                .unwrap_or_default();
            if choice == accent::MANUAL_CHOICE {
                if let Some(d) = &desk {
                    if d.settings_schema()
                        .is_some_and(|s| s.has_key(accent::MANUAL_PALETTE_KEY))
                    {
                        let raw = d.string(accent::MANUAL_PALETTE_KEY).to_string();
                        if let Some(cfg) =
                            ringo_common::manual_palette::ManualPaletteConfig::from_json(&raw)
                        {
                            let hex = if dark { &cfg.dark.primary } else { &cfg.light.primary };
                            if let Some(rgb) = ringo_common::color::parse_hex_rgb(hex) {
                                return rgb;
                            }
                        }
                    }
                }
            } else if choice == "multicolor" {
                let state_home = std::env::var_os("XDG_STATE_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state"))
                    });
                if let Some(state_home) = state_home {
                    let pal_path = ringo_common::state::matugen_palette_path(&state_home);
                    if let Some(pal) = ringo_common::matugen::load_matugen_palette(&pal_path) {
                        if pal.active {
                            let tok = if dark { pal.dark } else { pal.light };
                            if let Some(hex) = tok.and_then(|t| t.primary) {
                                if let Some(rgb) = ringo_common::color::parse_hex_rgb(&hex) {
                                    return rgb;
                                }
                            }
                        }
                    }
                }
            }
            let native = iface
                .as_ref()
                .filter(|i| i.settings_schema().is_some_and(|s| s.has_key(accent::NATIVE_KEY)))
                .map(|i| i.string(accent::NATIVE_KEY).to_string())
                .unwrap_or_else(|| "blue".to_string());
            let hex = match native.as_str() {
                "purple" => "#9141ac",
                "pink" => "#d56199",
                "red" => "#e62d42",
                "orange" => "#ed5b00",
                "yellow" => "#c88800",
                "green" => "#3a944a",
                "teal" => "#2190a4",
                "slate" => "#6f8396",
                _ => "#3584e4",
            };
            ringo_common::color::parse_hex_rgb(hex).unwrap_or([0x35, 0x84, 0xe4])
        }
    };
    for def in APP_ICON_STYLES {
        let preview = chrome::build_app_icon_style_preview(def.mode, resolve_preview_accent.clone());
        if def.mode == ringo_common::icon_style::PIXEL_ART {
            pixel_preview_area = Some(preview.clone());
        }
        let button = gtk::ToggleButton::new();
        button.add_css_class("appearance-mode-card");
        button.set_child(Some(&preview));
        button.set_tooltip_text(Some(def.label));
        button.update_property(&[gtk::accessible::Property::Label(def.label)]);
        if let Some(first) = &first_icon_btn {
            button.set_group(Some(first));
        } else {
            first_icon_btn = Some(button.clone());
        }
        button.set_active(def.mode == current_icon_style);
        if !has_icon_style_key {
            button.set_sensitive(false);
            button.set_tooltip_text(Some(
                "Ringo デスクトップ (org.ringo.shell.extensions.desktop::app-icon-style) のスキーマが見つかりません",
            ));
        }

        let lbl = app_common::make_label(def.label, "appearance-mode-label", false, false, false);
        lbl.set_xalign(0.5);
        if def.mode == current_icon_style {
            lbl.add_css_class("active");
        }

        let item = app_common::make_box(true, 5, "appearance-mode-item");
        item.append(&button);
        item.append(&lbl);

        let state_style = Rc::clone(&state);
        let style_key = def.mode;
        button.connect_toggled(move |btn| {
            if !btn.is_active() || state_style.syncing_icon_style.get() {
                return;
            }
            for (&s, label) in state_style.icon_style_labels.borrow().iter() {
                if s == style_key {
                    label.add_css_class("active");
                } else {
                    label.remove_css_class("active");
                }
            }
            if let Some(d) = &state_style.desktop {
                if d.settings_schema()
                    .is_some_and(|s| s.has_key(APP_ICON_STYLE_KEY))
                    && d.string(APP_ICON_STYLE_KEY).as_str() != style_key
                {
                    let _ = d.set_string(APP_ICON_STYLE_KEY, style_key);
                }
            }
        });
        state.icon_style_buttons.borrow_mut().insert(def.mode, button);
        state.icon_style_labels.borrow_mut().insert(def.mode, lbl);
        icon_style_picker.append(&item);
    }

    // Desktop widget style cards (Liquid Glass / accent-colored 16-bit pixel art)
    let has_widget_style_key = state.desktop.as_ref().is_some_and(|d| {
        d.settings_schema()
            .is_some_and(|s| s.has_key(WIDGET_STYLE_KEY))
    });
    let resolve_preview_tint = {
        let pulsar = pulsar_glass.clone();
        let desk = desktop.clone();
        move || -> f64 {
            if let Some(pg) = &pulsar {
                if let Some(schema) = pg.settings_schema() {
                    if schema.has_key("desktop-widget-tint-strength") {
                        return pg.double("desktop-widget-tint-strength");
                    }
                    if schema.has_key("menu-tint-strength") {
                        return pg.double("menu-tint-strength");
                    }
                }
            }
            if let Some(d) = &desk {
                if d.settings_schema().is_some_and(|s| s.has_key(GLASS_KEY)) {
                    return d.double(GLASS_KEY);
                }
            }
            common_glass::DEFAULT_TINT
        }
    };
    let current_widget_style = state.current_widget_style();
    let mut first_widget_btn: Option<gtk::ToggleButton> = None;
    let mut widget_pixel_preview_area: Option<gtk::DrawingArea> = None;
    let mut widget_preview_areas: Vec<gtk::DrawingArea> = Vec::new();
    for def in WIDGET_STYLES {
        let preview = chrome::build_widget_style_preview(
            def.mode,
            resolve_preview_accent.clone(),
            resolve_preview_tint.clone(),
        );
        widget_preview_areas.push(preview.clone());
        if def.mode == ringo_common::widget_style::PIXEL_ART {
            widget_pixel_preview_area = Some(preview.clone());
        }
        let button = gtk::ToggleButton::new();
        button.add_css_class("appearance-mode-card");
        button.set_child(Some(&preview));
        button.set_tooltip_text(Some(def.label));
        button.update_property(&[gtk::accessible::Property::Label(def.label)]);
        if let Some(first) = &first_widget_btn {
            button.set_group(Some(first));
        } else {
            first_widget_btn = Some(button.clone());
        }
        button.set_active(def.mode == current_widget_style);
        if !has_widget_style_key {
            button.set_sensitive(false);
            button.set_tooltip_text(Some(
                "Ringo デスクトップ (org.ringo.shell.extensions.desktop::widget-style) のスキーマが見つかりません",
            ));
        }

        let lbl = app_common::make_label(def.label, "appearance-mode-label", false, false, false);
        lbl.set_xalign(0.5);
        if def.mode == current_widget_style {
            lbl.add_css_class("active");
        }

        let item = app_common::make_box(true, 5, "appearance-mode-item");
        item.append(&button);
        item.append(&lbl);

        let state_style = Rc::clone(&state);
        let style_key = def.mode;
        button.connect_toggled(move |btn| {
            if !btn.is_active() || state_style.syncing_widget_style.get() {
                return;
            }
            for (&s, label) in state_style.widget_style_labels.borrow().iter() {
                if s == style_key {
                    label.add_css_class("active");
                } else {
                    label.remove_css_class("active");
                }
            }
            if let Some(d) = &state_style.desktop {
                if d.settings_schema()
                    .is_some_and(|s| s.has_key(WIDGET_STYLE_KEY))
                    && d.string(WIDGET_STYLE_KEY).as_str() != style_key
                {
                    let _ = d.set_string(WIDGET_STYLE_KEY, style_key);
                }
            }
        });
        state.widget_style_buttons.borrow_mut().insert(def.mode, button);
        state.widget_style_labels.borrow_mut().insert(def.mode, lbl);
        widget_style_picker.append(&item);
    }

    let state_add = Rc::clone(&state);
    add_button.connect_clicked(move |_| {
        state_add.choose_picture();
    });

    state.populate_wallpapers();
    state.sync_mode_buttons();
    state.sync_icon_style_buttons();
    state.sync_widget_style_buttons();

    root.connect_map(clone!(
        #[strong]
        state,
        move |_| {
            state.images_active.set(true);
            state.refresh_images();
        }
    ));
    root.connect_unmap(clone!(
        #[strong]
        state,
        move |_| {
            state.images_active.set(false);
            state.loader.cancel_all();
        }
    ));

    if let Some(iface) = &interface {
        let px_area_cs = pixel_preview_area.clone();
        let wpx_area_cs = widget_pixel_preview_area.clone();
        iface.connect_changed(
            Some("color-scheme"),
            clone!(
                #[strong]
                state,
                move |_, _| {
                    state.sync_mode_buttons();
                    state.refresh_images();
                    if let Some(area) = &px_area_cs {
                        area.queue_draw();
                    }
                    if let Some(area) = &wpx_area_cs {
                        area.queue_draw();
                    }
                }
            ),
        );
        if iface
            .settings_schema()
            .is_some_and(|s| s.has_key(accent::NATIVE_KEY))
        {
            let px_area_ac = pixel_preview_area.clone();
            let wpx_area_ac = widget_pixel_preview_area.clone();
            iface.connect_changed(Some(accent::NATIVE_KEY), move |_, _| {
                if let Some(area) = &px_area_ac {
                    area.queue_draw();
                }
                if let Some(area) = &wpx_area_ac {
                    area.queue_draw();
                }
            });
        }
    }
    if let Some(desk) = &desktop {
        desk.connect_changed(
            Some(AUTO_KEY),
            clone!(
                #[strong]
                state,
                move |_, _| {
                    state.sync_mode_buttons();
                }
            ),
        );
        if desk
            .settings_schema()
            .is_some_and(|s| s.has_key(APP_ICON_STYLE_KEY))
        {
            desk.connect_changed(
                Some(APP_ICON_STYLE_KEY),
                clone!(
                    #[strong]
                    state,
                    move |_, _| {
                        state.sync_icon_style_buttons();
                    }
                ),
            );
        }
        if desk
            .settings_schema()
            .is_some_and(|s| s.has_key(WIDGET_STYLE_KEY))
        {
            desk.connect_changed(
                Some(WIDGET_STYLE_KEY),
                clone!(
                    #[strong]
                    state,
                    move |_, _| {
                        state.sync_widget_style_buttons();
                    }
                ),
            );
        }
        for key in [
            accent::CUSTOM_KEY,
            accent::MULTICOLOR_NATIVE_KEY,
            accent::MANUAL_PALETTE_KEY,
        ] {
            if desk.settings_schema().is_some_and(|s| s.has_key(key)) {
                let px_area_dk = pixel_preview_area.clone();
                let wpx_area_dk = widget_pixel_preview_area.clone();
                desk.connect_changed(Some(key), move |_, _| {
                    if let Some(area) = &px_area_dk {
                        area.queue_draw();
                    }
                    if let Some(area) = &wpx_area_dk {
                        area.queue_draw();
                    }
                });
            }
        }
        if desk.settings_schema().is_some_and(|s| s.has_key(GLASS_KEY)) {
            let areas = widget_preview_areas.clone();
            desk.connect_changed(Some(GLASS_KEY), move |_, _| {
                for area in &areas {
                    area.queue_draw();
                }
            });
            let _ = desk.double(GLASS_KEY);
        }
    }
    if let Some(pg) = &state.pulsar_glass {
        let schema = pg.settings_schema();
        for key in ["desktop-widget-tint-strength", "menu-tint-strength"] {
            if schema.as_ref().is_some_and(|s| s.has_key(key)) {
                let areas = widget_preview_areas.clone();
                pg.connect_changed(Some(key), move |_, _| {
                    for area in &areas {
                        area.queue_draw();
                    }
                });
                let _ = pg.double(key);
            }
        }
    }
    for area in [pixel_preview_area.as_ref(), widget_pixel_preview_area.as_ref()]
        .into_iter()
        .flatten()
    {
        let style_mgr = adw::StyleManager::default();
        let area_weak = area.downgrade();
        let handler_id = Rc::new(RefCell::new(None::<glib::SignalHandlerId>));
        let hid_map = Rc::clone(&handler_id);
        let sm_map = style_mgr.clone();
        area.connect_map(move |_| {
            if hid_map.borrow().is_some() {
                return;
            }
            let aw = area_weak.clone();
            let id = sm_map.connect_accent_color_notify(move |_| {
                if let Some(a) = aw.upgrade() {
                    a.queue_draw();
                }
            });
            *hid_map.borrow_mut() = Some(id);
        });
        let hid_unmap = handler_id;
        area.connect_unmap(move |_| {
            if let Some(id) = hid_unmap.borrow_mut().take() {
                style_mgr.disconnect(id);
            }
        });
    }
    if let Some(bg) = &background {
        bg.connect_changed(
            Some("picture-uri"),
            clone!(
                #[strong]
                state,
                move |_, _| {
                    on_wallpaper_changed(&state);
                }
            ),
        );
        bg.connect_changed(
            Some("picture-uri-dark"),
            clone!(
                #[strong]
                state,
                move |_, _| {
                    on_wallpaper_changed(&state);
                }
            ),
        );
    }

    // Load current appearance cache size asynchronously on panel creation.
    {
        let (tx, rx) = mpsc::channel::<Option<u64>>();
        std::thread::spawn(move || {
            let size_bytes = invoke_appearance_apply(&["--cache-size"])
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
                .and_then(|v| v.get("bytes").and_then(|b| b.as_u64()));
            let _ = tx.send(size_bytes);
        });
        let status_weak = cache_status_label.downgrade();
        glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
            let Some(lbl) = status_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            match rx.try_recv() {
                Ok(Some(bytes)) => {
                    lbl.set_label(&format!(
                        "生成済みのカラーやアイコンのキャッシュを削除し、現在の外観を再構築します（現在: {}）",
                        format_bytes_ja(bytes)
                    ));
                    glib::ControlFlow::Break
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            }
        });
    }

    // Wire up cache-clear button.
    {
        let status_weak = cache_status_label.downgrade();
        let btn_weak = clear_cache_btn.downgrade();
        let loader_clear = Rc::clone(&state.loader);
        let preview_clear = pixel_preview_area.clone();
        let wpreview_clear = widget_pixel_preview_area.clone();
        clear_cache_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            btn.set_label("削除中…");
            if let Some(lbl) = status_weak.upgrade() {
                lbl.set_label("外観キャッシュを削除して現在の外観を再構築しています…");
            }
            loader_clear.clear_cache();

            let (tx, rx) = mpsc::channel::<Result<std::process::Output, String>>();
            std::thread::spawn(move || {
                let _ = tx.send(invoke_appearance_apply(&["--clear-cache", "--json"]));
            });

            let status_done = status_weak.clone();
            let btn_done = btn_weak.clone();
            let preview_done = preview_clear.as_ref().map(|p| p.downgrade());
            let wpreview_done = wpreview_clear.as_ref().map(|p| p.downgrade());
            glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
                let res = match rx.try_recv() {
                    Ok(r) => r,
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if let Some(b) = btn_done.upgrade() {
                            b.set_label("外観に関係するキャッシュデータを削除");
                            b.set_sensitive(true);
                        }
                        return glib::ControlFlow::Break;
                    }
                };
                if let Some(b) = btn_done.upgrade() {
                    b.set_label("外観に関係するキャッシュデータを削除");
                    b.set_sensitive(true);
                }
                if let Some(area) = preview_done.as_ref().and_then(|w| w.upgrade()) {
                    area.queue_draw();
                }
                if let Some(area) = wpreview_done.as_ref().and_then(|w| w.upgrade()) {
                    area.queue_draw();
                }
                if let Some(lbl) = status_done.upgrade() {
                    match res {
                        Ok(out) if out.status.success() => {
                            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
                            {
                                let freed = v
                                    .get("freed_bytes")
                                    .and_then(|x| x.as_u64())
                                    .unwrap_or(0);
                                let remaining = v
                                    .get("remaining_bytes")
                                    .and_then(|x| x.as_u64())
                                    .unwrap_or(0);
                                lbl.set_label(&format!(
                                    "キャッシュを削除しました（{} 解放・現在のキャッシュ: {}）",
                                    format_bytes_ja(freed),
                                    format_bytes_ja(remaining)
                                ));
                            } else {
                                lbl.set_label("キャッシュを削除しました");
                            }
                        }
                        Ok(out) => {
                            let err = String::from_utf8_lossy(&out.stderr);
                            let msg = err.trim();
                            if msg.is_empty() {
                                lbl.set_label(&format!(
                                    "キャッシュの削除に失敗しました（終了コード: {}）",
                                    out.status
                                ));
                            } else {
                                lbl.set_label(&format!("キャッシュの削除に失敗しました: {msg}"));
                            }
                        }
                        Err(e) => {
                            lbl.set_label(&format!("キャッシュの削除に失敗しました: {e}"));
                        }
                    }
                }
                glib::ControlFlow::Break
            });
        });
    }

    root
}

fn on_wallpaper_changed(state: &Rc<AppearanceState>) {
    let current = state.current_path();
    state.set_preview(current.as_deref());
    let Some(cur) = current else {
        return;
    };
    let resolved = path_key(&cur);
    let known = state
        .tiles
        .borrow()
        .iter()
        .any(|t| t.choice.matches(Some(resolved.as_path())));
    if !known {
        state.populate_wallpapers();
    } else {
        state.mark_selected(Some(&resolved));
    }
}

pub fn self_check_wallpaper_loader() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "system-settings-wp-check-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create temp dir: {e}"))?;

    let result = (|| -> Result<(), String> {
        let svg_path = dir.join("check.svg");
        std::fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180"><rect width="320" height="180" fill="#2266cc"/></svg>"##,
        )
        .map_err(|e| format!("write svg: {e}"))?;

        let png_path = dir.join("check.png");
        let pb = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 64, 64)
            .ok_or_else(|| "Pixbuf::new failed".to_string())?;
        pb.fill(0x3388ccff);
        pb.savev(&png_path, "png", &[])
            .map_err(|e| format!("save png: {e}"))?;

        let loader = ImageLoader::new(16);
        let pic_svg = gtk::Picture::new();
        let pic_png = gtk::Picture::new();

        // Reproduce cancel_all() + immediate re-request of the exact same CacheKey
        loader.request(Some(&svg_path), 128, 72, &pic_svg);
        loader.request(Some(&png_path), 280, 158, &pic_png);
        loader.cancel_all();
        loader.request(Some(&svg_path), 128, 72, &pic_svg);
        loader.request(Some(&png_path), 280, 158, &pic_png);

        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            while ctx.iteration(false) {}
            if pic_svg.paintable().is_some() && pic_png.paintable().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let svg_tex = pic_svg
            .paintable()
            .ok_or_else(|| "SVG wallpaper failed to load after cancel+re-request".to_string())?;
        let png_tex = pic_png
            .paintable()
            .ok_or_else(|| "PNG wallpaper failed to load after cancel+re-request".to_string())?;
        if svg_tex.intrinsic_width() != 128 || svg_tex.intrinsic_height() != 72 {
            return Err(format!(
                "unexpected SVG texture size: {}x{}",
                svg_tex.intrinsic_width(),
                svg_tex.intrinsic_height()
            ));
        }
        if png_tex.intrinsic_width() != 280 || png_tex.intrinsic_height() != 158 {
            return Err(format!(
                "unexpected PNG texture size: {}x{}",
                png_tex.intrinsic_width(),
                png_tex.intrinsic_height()
            ));
        }
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&dir);
    result
}

pub fn self_check_liquid_glass() -> Result<(), String> {
    let Some((settings, keys)) = pulsar_glass_settings() else {
        return Err("pulsar_glass_settings() returned None".to_string());
    };
    if keys.is_empty() {
        return Err("pulsar_glass_settings() returned empty keys".to_string());
    }
    if !keys.iter().any(|k| k == "dock-tint-strength") {
        return Err("pulsar_glass_settings() missing dock-tint-strength".to_string());
    }
    if !keys.iter().any(|k| k == "desktop-widget-tint-strength") {
        return Err("pulsar_glass_settings() missing desktop-widget-tint-strength".to_string());
    }
    let desktop_glass = helpers::try_settings(GLASS_SCHEMA).filter(|s| {
        s.settings_schema()
            .is_some_and(|schema| schema.has_key(GLASS_KEY))
    });
    let orig_desktop = desktop_glass.as_ref().map(|s| s.double(GLASS_KEY));
    let originals: Vec<(String, f64)> = keys.iter().map(|k| (k.clone(), settings.double(k))).collect();
    if !apply_pulsar_glass_value(&settings, &keys, desktop_glass.as_ref(), 0.25) {
        return Err("apply_pulsar_glass_value(0.25) returned false".to_string());
    }
    for key in &keys {
        let got = settings.double(key);
        if (got - 0.25).abs() > 1e-9 {
            return Err(format!("expected {key} == 0.25 after apply, got {got}"));
        }
    }
    if let Some(desktop) = &desktop_glass {
        let got = desktop.double(GLASS_KEY);
        if (got - 0.25).abs() > 1e-9 {
            return Err(format!(
                "expected desktop glass-tint == 0.25 after apply, got {got}"
            ));
        }
    }
    let Some(schema) = settings.settings_schema() else {
        return Err("missing settings schema during restore".to_string());
    };
    let tx = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
    tx.delay();
    for (key, val) in &originals {
        if tx.set_double(key, *val).is_err() {
            tx.revert();
            return Err(format!("failed to restore {key} to {val}"));
        }
    }
    tx.apply();
    if let (Some(desktop), Some(orig)) = (&desktop_glass, orig_desktop) {
        let _ = desktop.set_double(GLASS_KEY, orig);
    }
    for (key, expected) in &originals {
        let got = settings.double(key);
        if (got - expected).abs() > 1e-9 {
            return Err(format!("expected {key} == {expected} after restore, got {got}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "system-settings-appearance-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn read_pulsar_schema_id_parses_metadata_and_falls_back() {
        let d_valid = temp_dir("valid");
        std::fs::write(
            d_valid.join("metadata.json"),
            r#"{"uuid":"liquid-glass@ringo.local","settings-schema":"org.ringo.shell.extensions.liquid-glass"}"#,
        )
        .unwrap();
        assert_eq!(
            read_pulsar_schema_id(&d_valid),
            "org.ringo.shell.extensions.liquid-glass"
        );
        let _ = std::fs::remove_dir_all(&d_valid);

        let d_custom = temp_dir("custom");
        std::fs::write(
            d_custom.join("metadata.json"),
            r#"{"settings-schema":"  com.example.CustomGlass  "}"#,
        )
        .unwrap();
        assert_eq!(read_pulsar_schema_id(&d_custom), "com.example.CustomGlass");
        let _ = std::fs::remove_dir_all(&d_custom);

        let d_missing = temp_dir("missing");
        assert_eq!(read_pulsar_schema_id(&d_missing), PULSAR_SCHEMA);
        let _ = std::fs::remove_dir_all(&d_missing);

        let d_blank = temp_dir("blank");
        std::fs::write(
            d_blank.join("metadata.json"),
            r#"{"settings-schema":"   "}"#,
        )
        .unwrap();
        assert_eq!(read_pulsar_schema_id(&d_blank), PULSAR_SCHEMA);
        let _ = std::fs::remove_dir_all(&d_blank);

        let d_malformed = temp_dir("malformed");
        std::fs::write(d_malformed.join("metadata.json"), "{not json").unwrap();
        assert_eq!(read_pulsar_schema_id(&d_malformed), PULSAR_SCHEMA);
        let _ = std::fs::remove_dir_all(&d_malformed);
    }
}
