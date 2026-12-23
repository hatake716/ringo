mod json;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

use gdk_pixbuf::prelude::PixbufAnimationExt;
use gdk_pixbuf::{InterpType, Pixbuf, PixbufAnimation};

use crate::json::JsonValue;

#[derive(Debug, Clone)]
pub struct PreviewError(pub String);

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PreviewError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewCategory {
    Image,
    AnimatedImage,
    Svg,
    Video,
    Audio,
    Pdf,
    Text,
    Archive,
    Directory,
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailData {
    pub width: i32,
    pub height: i32,
    pub png_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaMetadata {
    pub duration_secs: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codec: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    mtime: i64,
    size_px: u32,
}

struct CacheInner {
    max_entries: usize,
    map: HashMap<CacheKey, ThumbnailData>,
    lru: VecDeque<CacheKey>, // front = least recently used, back = most recently used
}

impl CacheInner {
    fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            map: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    fn touch(&mut self, key: &CacheKey) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            if let Some(item) = self.lru.remove(pos) {
                self.lru.push_back(item);
            }
        }
    }

    fn get(&mut self, key: &CacheKey) -> Option<ThumbnailData> {
        let val = self.map.get(key)?.clone();
        self.touch(key);
        Some(val)
    }

    fn insert(&mut self, key: CacheKey, val: ThumbnailData) {
        if self.max_entries == 0 {
            return;
        }
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), val);
            self.touch(&key);
            return;
        }
        while self.map.len() >= self.max_entries {
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
        self.map.insert(key.clone(), val);
        self.lru.push_back(key);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.lru.clear();
    }
}

struct PreviewJob {
    path: PathBuf,
    mime_type: String,
    mtime: i64,
    size_px: u32,
    on_ready: Box<dyn FnOnce(Result<ThumbnailData, PreviewError>) + Send>,
}

pub struct PreviewCache {
    cache: Arc<Mutex<CacheInner>>,
    sender: Mutex<Option<mpsc::Sender<PreviewJob>>>,
    shutdown: Arc<AtomicBool>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl fmt::Debug for PreviewCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("PreviewCache")
            .field("entries", &inner.map.len())
            .field("max_entries", &inner.max_entries)
            .finish()
    }
}

impl Default for PreviewCache {
    fn default() -> Self {
        Self::new(256)
    }
}

impl Drop for PreviewCache {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Drop the sender so idle workers waiting on recv() wake up and exit cleanly.
        let _ = self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
        let handles = std::mem::take(&mut *self.workers.lock().unwrap_or_else(|e| e.into_inner()));
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl PreviewCache {
    pub fn new(max_entries: usize) -> Self {
        let cache = Arc::new(Mutex::new(CacheInner::new(max_entries)));
        let (tx, rx) = mpsc::channel::<PreviewJob>();
        let rx = Arc::new(Mutex::new(rx));
        let shutdown = Arc::new(AtomicBool::new(false));

        let worker_count = thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(2);

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let rx = Arc::clone(&rx);
            let cache = Arc::clone(&cache);
            let shutdown = Arc::clone(&shutdown);
            let builder = thread::Builder::new().name(format!("finder-preview-{idx}"));
            let handle = builder
                .spawn(move || loop {
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    let job = {
                        let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                        guard.recv()
                    };
                    let Ok(job) = job else {
                        break;
                    };
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }

                    let key = CacheKey {
                        path: job.path.clone(),
                        mtime: job.mtime,
                        size_px: job.size_px,
                    };

                    let cached = cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&key);
                    let result = match cached {
                        Some(hit) => Ok(hit),
                        None => {
                            let generated =
                                generate_thumbnail(&job.path, &job.mime_type, job.size_px);
                            if let Ok(ref thumb) = generated {
                                cache
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(key, thumb.clone());
                            }
                            generated
                        }
                    };
                    (job.on_ready)(result);
                })
                .expect("failed to spawn preview worker thread");
            workers.push(handle);
        }

        Self {
            cache,
            sender: Mutex::new(Some(tx)),
            shutdown,
            workers: Mutex::new(workers),
        }
    }

    pub fn get_cached(&self, path: &Path, mtime: i64, size_px: u32) -> Option<ThumbnailData> {
        let key = CacheKey {
            path: path.to_path_buf(),
            mtime,
            size_px,
        };
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
    }

    pub fn get_or_generate_sync(
        &self,
        path: &Path,
        mime_type: &str,
        mtime: i64,
        size_px: u32,
    ) -> Result<ThumbnailData, PreviewError> {
        if let Some(hit) = self.get_cached(path, mtime, size_px) {
            return Ok(hit);
        }
        let thumb = generate_thumbnail(path, mime_type, size_px)?;
        let key = CacheKey {
            path: path.to_path_buf(),
            mtime,
            size_px,
        };
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, thumb.clone());
        Ok(thumb)
    }

    pub fn request_async(
        &self,
        path: PathBuf,
        mime_type: String,
        mtime: i64,
        size_px: u32,
        on_ready: Box<dyn FnOnce(Result<ThumbnailData, PreviewError>) + Send>,
    ) {
        if let Some(hit) = self.get_cached(&path, mtime, size_px) {
            on_ready(Ok(hit));
            return;
        }
        let job = PreviewJob {
            path,
            mime_type,
            mtime,
            size_px,
            on_ready,
        };
        let tx_guard = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref tx) = *tx_guard {
            if let Err(err) = tx.send(job) {
                (err.0.on_ready)(Err(PreviewError("Preview worker queue closed".into())));
            }
        } else {
            (job.on_ready)(Err(PreviewError("Preview cache is shutting down".into())));
        }
    }

    pub fn clear(&self) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn len(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .is_empty()
    }
}

pub fn classify_preview(path: &Path, mime_type: &str, is_dir: bool) -> PreviewCategory {
    let mime = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    if is_dir || mime == "inode/directory" {
        return PreviewCategory::Directory;
    }

    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if matches!(ext.as_str(), "svg" | "svgz")
        || matches!(mime.as_str(), "image/svg+xml" | "image/svg")
    {
        return PreviewCategory::Svg;
    }

    if matches!(ext.as_str(), "gif" | "apng" | "webp")
        || matches!(mime.as_str(), "image/gif" | "image/apng" | "image/webp")
    {
        return PreviewCategory::AnimatedImage;
    }

    if matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "bmp"
            | "ico"
            | "tiff"
            | "tif"
            | "avif"
            | "heic"
            | "heif"
            | "jxl"
            | "ppm"
            | "pgm"
            | "pbm"
            | "tga"
            | "xbm"
            | "xpm"
    ) || mime.starts_with("image/")
    {
        return PreviewCategory::Image;
    }

    if matches!(
        ext.as_str(),
        "mp4"
            | "mkv"
            | "webm"
            | "mov"
            | "avi"
            | "m4v"
            | "flv"
            | "wmv"
            | "mpg"
            | "mpeg"
            | "mts"
            | "m2ts"
            | "3gp"
            | "ogv"
    ) || mime.starts_with("video/")
    {
        return PreviewCategory::Video;
    }

    if matches!(
        ext.as_str(),
        "mp3"
            | "flac"
            | "wav"
            | "ogg"
            | "opus"
            | "m4a"
            | "aac"
            | "wma"
            | "aiff"
            | "aif"
            | "alac"
            | "oga"
            | "spx"
            | "wv"
            | "ape"
            | "mid"
            | "midi"
    ) || mime.starts_with("audio/")
    {
        return PreviewCategory::Audio;
    }

    if ext == "pdf" || matches!(mime.as_str(), "application/pdf" | "application/x-pdf") {
        return PreviewCategory::Pdf;
    }

    if matches!(
        ext.as_str(),
        "zip"
            | "tar"
            | "gz"
            | "bz2"
            | "xz"
            | "zst"
            | "tgz"
            | "tbz2"
            | "txz"
            | "tzst"
            | "7z"
            | "rar"
            | "iso"
            | "lz4"
            | "lzma"
            | "cab"
            | "ar"
            | "deb"
            | "rpm"
            | "cpio"
            | "jar"
            | "war"
            | "ear"
    ) || matches!(
        mime.as_str(),
        "application/zip"
            | "application/x-tar"
            | "application/gzip"
            | "application/x-gzip"
            | "application/x-bzip2"
            | "application/x-xz"
            | "application/zstd"
            | "application/x-zstd"
            | "application/x-7z-compressed"
            | "application/vnd.rar"
            | "application/x-rar"
            | "application/x-rar-compressed"
            | "application/x-iso9660-image"
            | "application/x-compressed-tar"
            | "application/x-bzip-compressed-tar"
            | "application/x-xz-compressed-tar"
            | "application/java-archive"
    ) {
        return PreviewCategory::Archive;
    }

    if is_text_extension(&ext) || is_text_filename(&file_name) || is_text_mime(&mime) {
        return PreviewCategory::Text;
    }

    PreviewCategory::Binary
}

fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "nix"
            | "py"
            | "pyi"
            | "js"
            | "mjs"
            | "cjs"
            | "jsx"
            | "ts"
            | "tsx"
            | "json"
            | "jsonc"
            | "json5"
            | "toml"
            | "yaml"
            | "yml"
            | "md"
            | "markdown"
            | "rst"
            | "txt"
            | "text"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "html"
            | "htm"
            | "xhtml"
            | "xml"
            | "xsl"
            | "c"
            | "cpp"
            | "cc"
            | "cxx"
            | "h"
            | "hpp"
            | "hh"
            | "hxx"
            | "go"
            | "sql"
            | "conf"
            | "cfg"
            | "ini"
            | "env"
            | "log"
            | "csv"
            | "tsv"
            | "java"
            | "kt"
            | "kts"
            | "swift"
            | "rb"
            | "php"
            | "pl"
            | "pm"
            | "lua"
            | "r"
            | "scala"
            | "clj"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "hs"
            | "lhs"
            | "ml"
            | "mli"
            | "fs"
            | "fsx"
            | "elm"
            | "dart"
            | "zig"
            | "nim"
            | "v"
            | "vala"
            | "glsl"
            | "wgsl"
            | "proto"
            | "graphql"
            | "gql"
            | "cmake"
            | "mk"
            | "diff"
            | "patch"
            | "service"
            | "desktop"
            | "lock"
            | "tex"
            | "bib"
            | "org"
            | "adoc"
            | "typ"
    )
}

fn is_text_filename(name: &str) -> bool {
    matches!(
        name,
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "containerfile"
            | "cmakelists.txt"
            | "readme"
            | "license"
            | "copying"
            | "authors"
            | "changelog"
            | "flake.lock"
            | "cargo.lock"
            | "gemfile"
            | "rakefile"
            | ".gitignore"
            | ".gitattributes"
            | ".editorconfig"
            | ".bashrc"
            | ".zshrc"
            | ".profile"
    )
}

fn is_text_mime(mime: &str) -> bool {
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json"
                | "application/ld+json"
                | "application/xml"
                | "application/xhtml+xml"
                | "application/javascript"
                | "application/x-javascript"
                | "application/typescript"
                | "application/x-sh"
                | "application/x-shellscript"
                | "application/toml"
                | "application/yaml"
                | "application/x-yaml"
                | "application/sql"
        )
}

fn generate_thumbnail(
    path: &Path,
    mime_type: &str,
    size_px: u32,
) -> Result<ThumbnailData, PreviewError> {
    let is_dir = path.is_dir();
    let category = classify_preview(path, mime_type, is_dir);
    let target = size_px.max(1);

    match category {
        PreviewCategory::Image | PreviewCategory::Svg => generate_pixbuf_thumbnail(path, target),
        PreviewCategory::AnimatedImage => generate_animated_thumbnail(path, target),
        PreviewCategory::Pdf => {
            let png_bytes = render_pdf_page_png(path, 1, target)?;
            thumbnail_from_png_bytes(png_bytes)
        }
        PreviewCategory::Video => {
            let png_bytes = render_video_thumbnail_png(path, target)?;
            thumbnail_from_png_bytes(png_bytes)
        }
        other => Err(PreviewError(format!(
            "No thumbnail generator for category {other:?}"
        ))),
    }
}

fn generate_pixbuf_thumbnail(path: &Path, size_px: u32) -> Result<ThumbnailData, PreviewError> {
    let target = size_px.clamp(1, i32::MAX as u32) as i32;
    let pixbuf = Pixbuf::from_file_at_scale(path, target, target, true)
        .map_err(|e| PreviewError(format!("Failed to load image {}: {e}", path.display())))?;
    encode_pixbuf_png(&pixbuf)
}

fn generate_animated_thumbnail(path: &Path, size_px: u32) -> Result<ThumbnailData, PreviewError> {
    if let Ok(thumb) = generate_pixbuf_thumbnail(path, size_px) {
        return Ok(thumb);
    }

    let anim = PixbufAnimation::from_file(path)
        .map_err(|e| PreviewError(format!("Failed to load animation {}: {e}", path.display())))?;
    let frame = anim.static_image().ok_or_else(|| {
        PreviewError(format!("Animation {} has no static frame", path.display()))
    })?;

    let w = frame.width().max(1);
    let h = frame.height().max(1);
    let target = size_px.clamp(1, i32::MAX as u32) as f64;
    let scale = (target / w as f64).min(target / h as f64);
    let new_w = ((w as f64) * scale).round().max(1.0) as i32;
    let new_h = ((h as f64) * scale).round().max(1.0) as i32;

    let scaled = frame
        .scale_simple(new_w, new_h, InterpType::Bilinear)
        .ok_or_else(|| PreviewError("Failed to scale animation frame".into()))?;
    encode_pixbuf_png(&scaled)
}

fn encode_pixbuf_png(pixbuf: &Pixbuf) -> Result<ThumbnailData, PreviewError> {
    let png_bytes = pixbuf
        .save_to_bufferv("png", &[])
        .map_err(|e| PreviewError(format!("Failed to encode PNG: {e}")))?;
    Ok(ThumbnailData {
        width: pixbuf.width(),
        height: pixbuf.height(),
        png_bytes,
    })
}

fn parse_png_dimensions(png_bytes: &[u8]) -> Option<(i32, i32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png_bytes.len() < 24 || &png_bytes[..8] != PNG_SIG || &png_bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png_bytes[16..20].try_into().ok()?) as i32;
    let h = u32::from_be_bytes(png_bytes[20..24].try_into().ok()?) as i32;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

fn thumbnail_from_png_bytes(png_bytes: Vec<u8>) -> Result<ThumbnailData, PreviewError> {
    let (width, height) = parse_png_dimensions(&png_bytes)
        .ok_or_else(|| PreviewError("Generated thumbnail is not a valid PNG".into()))?;
    Ok(ThumbnailData {
        width,
        height,
        png_bytes,
    })
}

fn render_video_thumbnail_png(path: &Path, size_px: u32) -> Result<Vec<u8>, PreviewError> {
    let vf = format!("scale=w={size_px}:h={size_px}:force_original_aspect_ratio=decrease");

    for seek in ["00:00:01", "00:00:00"] {
        let output = Command::new("ffmpeg")
            .args([
                "-y",
                "-nostats",
                "-loglevel",
                "error",
                "-ss",
                seek,
                "-i",
            ])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                &vf,
                "-f",
                "image2pipe",
                "-vcodec",
                "png",
                "pipe:1",
            ])
            .output()
            .map_err(|e| PreviewError(format!("Failed to run ffmpeg: {e}")))?;

        if output.status.success() && !output.stdout.is_empty() {
            return Ok(output.stdout);
        }

        if seek == "00:00:00" {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("ffmpeg exited with {}", output.status)
            } else {
                stderr
            };
            return Err(PreviewError(detail));
        }
    }

    Err(PreviewError("Failed to extract video thumbnail".into()))
}

struct ScopedTempDir {
    path: PathBuf,
}

impl ScopedTempDir {
    fn new(prefix: &str) -> Result<Self, PreviewError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("{prefix}-{}-{id}", std::process::id()));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(PreviewError(format!(
                        "Failed to create temp directory: {err}"
                    )))
                }
            }
        }
        Err(PreviewError(
            "Unable to allocate unique temp directory".into(),
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScopedTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Loads up to `max_bytes` of UTF-8/lossy text for Quick Look, rejecting binary files with NUL bytes.
pub fn load_quicklook_text(path: &Path, max_bytes: usize) -> Result<String, PreviewError> {
    let file = File::open(path)
        .map_err(|e| PreviewError(format!("Failed to open {}: {e}", path.display())))?;

    const NUL_SCAN_BYTES: usize = 8192;
    let read_limit = max_bytes.max(NUL_SCAN_BYTES).saturating_add(1);
    let mut buf = Vec::new();
    file.take(read_limit as u64)
        .read_to_end(&mut buf)
        .map_err(|e| PreviewError(format!("Failed to read {}: {e}", path.display())))?;

    let nul_window = &buf[..buf.len().min(NUL_SCAN_BYTES)];
    if nul_window.contains(&0) {
        return Err(PreviewError("Binary file detected (contains NUL byte)".into()));
    }

    if max_bytes == 0 {
        return Ok(String::new());
    }

    let truncated_at_cap = buf.len() > max_bytes;
    if truncated_at_cap {
        buf.truncate(max_bytes);
    }

    Ok(decode_lossy_utf8_at_boundary(&buf, truncated_at_cap))
}

fn decode_lossy_utf8_at_boundary(buf: &[u8], truncated_at_cap: bool) -> String {
    if !truncated_at_cap {
        return String::from_utf8_lossy(buf).into_owned();
    }

    // Trim an incomplete UTF-8 character cut off by `max_bytes`, while letting
    // any genuine invalid sequences earlier in the buffer convert via lossy decoding.
    let mut trimmed = buf;
    let tail_start = buf.len().saturating_sub(4);
    if let Err(err) = std::str::from_utf8(&buf[tail_start..]) {
        if err.error_len().is_none() {
            trimmed = &buf[..tail_start + err.valid_up_to()];
        } else {
            // Walk tail errors in case an invalid byte precedes an incomplete suffix.
            let mut rest = &buf[tail_start..];
            let mut offset = tail_start;
            loop {
                match std::str::from_utf8(rest) {
                    Ok(_) => break,
                    Err(e) => match e.error_len() {
                        Some(len) => {
                            let step = e.valid_up_to() + len;
                            offset += step;
                            rest = &rest[step..];
                        }
                        None => {
                            trimmed = &buf[..offset + e.valid_up_to()];
                            break;
                        }
                    },
                }
            }
        }
    }

    String::from_utf8_lossy(trimmed).into_owned()
}

fn single_stream_stem(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    for suffix in [
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lzma",
        ".tar.lz",
        ".tar.z",
    ] {
        if lower.ends_with(suffix) {
            return None;
        }
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if matches!(ext.as_str(), "gz" | "bz2" | "xz" | "zst" | "lzma" | "lz")
        && lower.len() > ext.len() + 1
    {
        let stem = &name[..name.len() - ext.len() - 1];
        if !stem.is_empty() {
            return Some(stem.to_string());
        }
    }
    None
}

fn apply_utf8_locale_if_needed(cmd: &mut Command) {
    let active = std::env::var("LC_ALL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LANG").ok());
    if matches!(active.as_deref(), None | Some("") | Some("C") | Some("POSIX")) {
        cmd.env("LC_ALL", "C.UTF-8");
    }
}

/// Lists archive entries using `bsdtar -tf <path> --`, capped at `max_lines`.
pub fn list_archive_contents(path: &Path, max_lines: usize) -> Result<Vec<String>, PreviewError> {
    if max_lines == 0 {
        return Ok(Vec::new());
    }
    let mut cmd = Command::new("bsdtar");
    apply_utf8_locale_if_needed(&mut cmd);
    let output = cmd
        .arg("-tf")
        .arg(path)
        .arg("--")
        .output()
        .map_err(|e| PreviewError(format!("Failed to run bsdtar: {e}")))?;

    if !output.status.success() {
        if let Some(stem) = single_stream_stem(path) {
            return Ok(vec![stem]);
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("bsdtar exited with {}", output.status)
        } else {
            stderr
        };
        return Err(PreviewError(detail));
    }

    let entries = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.trim_end_matches('\r').to_string())
        .filter(|line| !line.is_empty())
        .take(max_lines)
        .collect();
    Ok(entries)
}

/// Renders a 1-based PDF `page` to PNG bytes via `pdftoppm`.
pub fn render_pdf_page_png(
    path: &Path,
    page: usize,
    scale_px: u32,
) -> Result<Vec<u8>, PreviewError> {
    if page == 0 {
        return Err(PreviewError("PDF page numbers are 1-based".into()));
    }
    let temp_dir = ScopedTempDir::new("finder-preview-pdf")?;
    let prefix = temp_dir.path().join("page");
    let page_str = page.to_string();
    let scale_str = scale_px.max(1).to_string();

    let output = Command::new("pdftoppm")
        .env("LC_ALL", "C")
        .args([
            "-png",
            "-singlefile",
            "-f",
            &page_str,
            "-l",
            &page_str,
            "-scale-to",
            &scale_str,
        ])
        .arg(path)
        .arg(&prefix)
        .output()
        .map_err(|e| PreviewError(format!("Failed to run pdftoppm: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("pdftoppm exited with {}", output.status)
        } else {
            stderr
        };
        return Err(PreviewError(detail));
    }

    let png_path = temp_dir.path().join("page.png");
    fs::read(&png_path)
        .map_err(|e| PreviewError(format!("Failed to read rendered PDF PNG: {e}")))
}

fn parse_pdfinfo_page_count(stdout: &str) -> Option<usize> {
    for line in stdout.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("Pages:") {
            if let Ok(count) = rest.trim().parse::<usize>() {
                return Some(count);
            }
        }
    }
    None
}

/// Returns total page count of a PDF using `pdfinfo`.
pub fn pdf_page_count(path: &Path) -> Option<usize> {
    let output = Command::new("pdfinfo")
        .env("LC_ALL", "C")
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_pdfinfo_page_count(&stdout)
}

fn parse_duration_string(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Ok(secs) = trimmed.parse::<f64>() {
        if secs.is_finite() && secs >= 0.0 {
            return Some(secs.round() as u64);
        }
    }
    // Support HH:MM:SS(.frac) tag format used in some MKV/WebM files.
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() == 3 {
        let h: f64 = parts[0].parse().ok()?;
        let m: f64 = parts[1].parse().ok()?;
        let s: f64 = parts[2].parse().ok()?;
        let total = h * 3600.0 + m * 60.0 + s;
        if total.is_finite() && total >= 0.0 {
            return Some(total.round() as u64);
        }
    }
    None
}

fn parse_ffprobe_json(json_str: &str) -> Option<MediaMetadata> {
    let root = JsonValue::parse(json_str).ok()?;
    let streams = root
        .get("streams")
        .and_then(JsonValue::as_array)
        .unwrap_or(&[]);

    let is_attached_pic = |s: &JsonValue| {
        s.get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(JsonValue::as_u64)
            == Some(1)
    };

    let video_stream = streams.iter().find(|s| {
        s.get("codec_type").and_then(JsonValue::as_str) == Some("video") && !is_attached_pic(s)
    });
    let audio_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(JsonValue::as_str) == Some("audio"));

    let primary = video_stream.or(audio_stream).or_else(|| streams.first());

    let width = video_stream
        .and_then(|s| s.get("width"))
        .and_then(JsonValue::as_u64)
        .and_then(|w| u32::try_from(w).ok())
        .filter(|&w| w > 0);
    let height = video_stream
        .and_then(|s| s.get("height"))
        .and_then(JsonValue::as_u64)
        .and_then(|h| u32::try_from(h).ok())
        .filter(|&h| h > 0);
    let codec = primary
        .and_then(|s| s.get("codec_name"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let duration_secs = root
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(JsonValue::as_f64)
        .filter(|d| *d >= 0.0)
        .map(|d| d.round() as u64)
        .or_else(|| {
            primary
                .and_then(|s| s.get("duration"))
                .and_then(JsonValue::as_f64)
                .filter(|d| *d >= 0.0)
                .map(|d| d.round() as u64)
        })
        .or_else(|| {
            primary
                .and_then(|s| s.get("tags"))
                .and_then(|t| t.get("DURATION"))
                .and_then(JsonValue::as_str)
                .and_then(parse_duration_string)
        });

    if duration_secs.is_none() && width.is_none() && height.is_none() && codec.is_none() {
        return None;
    }

    Some(MediaMetadata {
        duration_secs,
        width,
        height,
        codec,
    })
}

/// Probes duration, dimensions, and codec of audio/video files via `ffprobe`.
pub fn media_metadata(path: &Path) -> Option<MediaMetadata> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_json(&stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gdk_pixbuf::Colorspace;
    use std::time::Duration;
    use tempfile::TempDir;

    fn write_synthetic_png(path: &Path, width: i32, height: i32) {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, true, 8, width, height)
            .expect("Pixbuf::new should succeed");
        pixbuf.fill(0x33_66_99_ff);
        let bytes = pixbuf
            .save_to_bufferv("png", &[])
            .expect("save_to_bufferv png should succeed");
        fs::write(path, bytes).expect("writing synthetic png should succeed");
    }

    #[test]
    fn classify_preview_matrix() {
        assert_eq!(
            classify_preview(Path::new("/tmp/folder"), "inode/directory", true),
            PreviewCategory::Directory
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/photo.png"), "", false),
            PreviewCategory::Image
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/photo.JPEG"), "image/jpeg", false),
            PreviewCategory::Image
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/noext"), "image/avif", false),
            PreviewCategory::Image
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/anim.gif"), "image/gif", false),
            PreviewCategory::AnimatedImage
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/sticker.webp"), "", false),
            PreviewCategory::AnimatedImage
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/vector.svg"), "image/svg+xml", false),
            PreviewCategory::Svg
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/vector.svgz"), "", false),
            PreviewCategory::Svg
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/clip.mp4"), "video/mp4", false),
            PreviewCategory::Video
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/stream.ts"), "video/mp2t", false),
            PreviewCategory::Video
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/song.flac"), "audio/flac", false),
            PreviewCategory::Audio
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/doc.pdf"), "application/pdf", false),
            PreviewCategory::Pdf
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/bundle.tar.zst"), "", false),
            PreviewCategory::Archive
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/disk.iso"), "", false),
            PreviewCategory::Archive
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/main.rs"), "", false),
            PreviewCategory::Text
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/app.ts"), "text/typescript", false),
            PreviewCategory::Text
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/app.ts"), "", false),
            PreviewCategory::Text
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/flake.nix"), "", false),
            PreviewCategory::Text
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/Makefile"), "", false),
            PreviewCategory::Text
        );
        assert_eq!(
            classify_preview(Path::new("/tmp/payload.bin"), "application/octet-stream", false),
            PreviewCategory::Binary
        );
    }

    #[test]
    fn preview_cache_sync_hit_lru_eviction_and_async() {
        let dir = TempDir::new().unwrap();
        let img1 = dir.path().join("one.png");
        let img2 = dir.path().join("two.png");
        let img3 = dir.path().join("three.png");
        write_synthetic_png(&img1, 32, 16);
        write_synthetic_png(&img2, 24, 24);
        write_synthetic_png(&img3, 40, 20);

        let cache = PreviewCache::new(2);
        assert!(cache.is_empty());

        let t1 = cache
            .get_or_generate_sync(&img1, "image/png", 100, 64)
            .expect("thumb 1");
        assert!(t1.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(t1.width > 0 && t1.height > 0);
        assert_eq!(cache.len(), 1);

        // Cache hit keeps entry and refreshes LRU position.
        let t1_hit = cache
            .get_cached(&img1, 100, 64)
            .expect("expected cache hit for img1");
        assert_eq!(t1, t1_hit);

        let _t2 = cache
            .get_or_generate_sync(&img2, "image/png", 100, 64)
            .expect("thumb 2");
        assert_eq!(cache.len(), 2);

        // Touch img1 so img2 becomes the least recently used entry.
        assert!(cache.get_cached(&img1, 100, 64).is_some());

        // Inserting img3 must evict img2, keeping img1 and img3.
        let _t3 = cache
            .get_or_generate_sync(&img3, "image/png", 100, 64)
            .expect("thumb 3");
        assert_eq!(cache.len(), 2);
        assert!(cache.get_cached(&img2, 100, 64).is_none());
        assert!(cache.get_cached(&img1, 100, 64).is_some());
        assert!(cache.get_cached(&img3, 100, 64).is_some());

        // Async request test on an uncached size.
        let (tx, rx) = mpsc::channel();
        cache.request_async(
            img1.clone(),
            "image/png".to_string(),
            200,
            48,
            Box::new(move |res| {
                let _ = tx.send(res);
            }),
        );
        let async_thumb = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("async preview callback timed out")
            .expect("async preview generation failed");
        assert!(async_thumb.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(cache.get_cached(&img1, 200, 48).is_some());

        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn load_quicklook_text_handles_utf8_boundaries_and_rejects_binary() {
        let dir = TempDir::new().unwrap();

        // Multi-byte UTF-8 boundary truncation ("あいうえお" = 15 bytes, 3 bytes per char).
        let utf8_path = dir.path().join("japanese.txt");
        fs::write(&utf8_path, "あいうえお").unwrap();
        let text = load_quicklook_text(&utf8_path, 10).expect("valid UTF-8 prefix");
        assert_eq!(text, "あいう");
        assert!(text.len() <= 10);

        // Invalid UTF-8 bytes in middle convert via lossy decoding without error.
        let lossy_path = dir.path().join("latin1.txt");
        fs::write(&lossy_path, b"hello \xff world").unwrap();
        let lossy = load_quicklook_text(&lossy_path, 64).expect("lossy UTF-8");
        assert_eq!(lossy, "hello \u{FFFD} world");

        // Binary NUL byte detection within first 8KB.
        let bin_path = dir.path().join("binary.dat");
        let mut payload = vec![b'a'; 128];
        payload[64] = 0;
        fs::write(&bin_path, payload).unwrap();
        assert!(load_quicklook_text(&bin_path, 64).is_err());
    }

    #[test]
    fn parse_pdfinfo_and_ffprobe_helpers() {
        let pdfinfo_out = "Title:          Sample\nPages:          42\nPage size:      612 x 792 pts\n";
        assert_eq!(parse_pdfinfo_page_count(pdfinfo_out), Some(42));
        assert_eq!(parse_pdfinfo_page_count("Title: NoPages\n"), None);

        let ffprobe_out = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_name": "h264",
                    "codec_type": "video",
                    "width": 1920,
                    "height": 1080,
                    "disposition": { "attached_pic": 0 }
                }
            ],
            "format": {
                "duration": "12.600000"
            }
        }"#;
        let meta = parse_ffprobe_json(ffprobe_out).expect("valid ffprobe json");
        assert_eq!(meta.duration_secs, Some(13));
        assert_eq!(meta.width, Some(1920));
        assert_eq!(meta.height, Some(1080));
        assert_eq!(meta.codec.as_deref(), Some("h264"));
    }

    #[test]
    fn svg_thumbnail_and_zero_capacity_cache() {
        let dir = TempDir::new().unwrap();
        let svg_path = dir.path().join("icon.svg");
        fs::write(
            &svg_path,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="red"/></svg>"#,
        )
        .unwrap();

        let cache = PreviewCache::new(0);
        let thumb = cache
            .get_or_generate_sync(&svg_path, "image/svg+xml", 1, 32)
            .expect("svg thumbnail");
        assert!(thumb.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(thumb.width, 32);
        assert_eq!(thumb.height, 32);
        assert!(cache.is_empty());
    }

    #[test]
    fn short_video_thumbnail_fallback_and_media_metadata() {
        if Command::new("ffmpeg").arg("-version").output().is_err()
            || Command::new("ffprobe").arg("-version").output().is_err()
        {
            return;
        }
        let dir = TempDir::new().unwrap();
        let vid_path = dir.path().join("short.mkv");
        let gen = Command::new("ffmpeg")
            .args([
                "-v",
                "quiet",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=160x120:d=0.3",
                "-f",
                "matroska",
            ])
            .arg(&vid_path)
            .output()
            .expect("ffmpeg command");
        assert!(gen.status.success(), "synthetic video generation failed");

        let cache = PreviewCache::new(4);
        let thumb = cache
            .get_or_generate_sync(&vid_path, "video/x-matroska", 1, 80)
            .expect("short video thumbnail via 00:00:00 fallback");
        assert!(thumb.png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(thumb.width <= 80 && thumb.height <= 80);

        let meta = media_metadata(&vid_path).expect("ffprobe metadata");
        assert_eq!(meta.width, Some(160));
        assert_eq!(meta.height, Some(120));
        assert!(meta.codec.is_some());
    }

    #[test]
    fn list_archive_contents_handles_utf8_zip_and_single_stream_gz() {
        if Command::new("bsdtar").arg("--version").output().is_err() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let src_name = "日本語.txt";
        fs::write(dir.path().join(src_name), "中身".as_bytes()).unwrap();
        let zip_path = dir.path().join("sample.zip");
        let mut create = Command::new("bsdtar");
        apply_utf8_locale_if_needed(&mut create);
        let status = create
            .arg("-acf")
            .arg(&zip_path)
            .arg("-C")
            .arg(dir.path())
            .arg("--")
            .arg(src_name)
            .status()
            .expect("create zip via bsdtar");
        assert!(status.success(), "bsdtar failed to create test zip");

        let entries = list_archive_contents(&zip_path, 50).expect("list zip entries");
        assert_eq!(entries, vec![src_name.to_string()]);

        const HELLO_GZ: &[u8] = &[
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0xcb, 0x48, 0xcd, 0xc9,
            0xc9, 0xe7, 0x02, 0x00, 0x20, 0x30, 0x3a, 0x36, 0x06, 0x00, 0x00, 0x00,
        ];
        let gz_path = dir.path().join("note.txt.gz");
        fs::write(&gz_path, HELLO_GZ).unwrap();
        let gz_entries = list_archive_contents(&gz_path, 50).expect("list single stream gz");
        assert_eq!(gz_entries, vec!["note.txt".to_string()]);
    }
}
