//! アルバム画像の読み込み。Python 版 apps/spotlight/artwork.py の Rust 移植。
//!
//! file:// と http(s) を読み (Spotify の oEmbed URL は JSON から実画像へ
//! 解決する)、バイト列をメインスレッドへ返す。デコードと 40px 縮小は
//! gdk_pixbuf::Pixbuf が Send でないためメインスレッドで行う (40px 一覧の
//! 行数ぶんだけなので許容)。失敗は黙って None (行は音楽アイコンのまま)。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// 一覧の行に表示する一辺の長さ (Python 版 ArtworkLoader(size=40) と同じ)。
pub const SIZE: i32 = 40;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const USER_AGENT: &str = "Ringo-Spotlight/1.7";

fn cache() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn curl(url: &str, timeout: &str) -> Option<Vec<u8>> {
    let output = std::process::Command::new("curl")
        .args(["-s", "-L", "--max-time", timeout, "-A", USER_AGENT, url])
        .output()
        .ok()?;
    let body = output.stdout;
    if !output.status.success() || body.is_empty() || body.len() > MAX_BYTES {
        return None;
    }
    Some(body)
}

fn read_source(source: &str) -> Option<Vec<u8>> {
    if let Some(rest) = source.strip_prefix("file://") {
        let path = crate::recent::percent_decode(rest);
        let data = std::fs::read(&path).ok()?;
        return (data.len() <= MAX_BYTES).then_some(data);
    }
    if source.starts_with("https://open.spotify.com/oembed") {
        // 旧 Spotify 取り込みは track ID しか残らないことがある。oEmbed の
        // 公開メタには認証なしで画像 URL がある。
        let metadata = curl(source, "5")
            .and_then(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())?;
        let thumb = metadata.get("thumbnail_url").and_then(|v| v.as_str())?;
        if !(thumb.starts_with("http://") || thumb.starts_with("https://")) {
            return None;
        }
        return curl(thumb, "5");
    }
    if source.starts_with("http://") || source.starts_with("https://") {
        return curl(source, "5");
    }
    None
}

/// URI から画像バイト列を読む。ワークヤースレッドから呼ぶこと (curl を
/// 待つので最大 10 秒ブロックする)。
pub fn fetch(source: &str) -> Option<Vec<u8>> {
    if source.is_empty() {
        return None;
    }
    if let Some(data) = cache().lock().ok()?.get(source) {
        return Some(data.clone());
    }
    let data = read_source(source)?;
    if let Ok(mut guard) = cache().lock() {
        // 1 画面分を超えたらさっと捨てる (LRU の簡略版)。
        if guard.len() > 128 {
            guard.clear();
        }
        guard.insert(source.to_string(), data.clone());
    }
    Some(data)
}

/// 画像バイト列を 40px の Texture にする (メインスレッド専用)。
pub fn texture(data: &[u8]) -> Option<gtk::gdk::Texture> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(data));
    let pixbuf =
        gdk_pixbuf::Pixbuf::from_stream_at_scale(&stream, SIZE, SIZE, true, gio::Cancellable::NONE)
            .ok()?;
    Some(gtk::gdk::Texture::for_pixbuf(&pixbuf))
}
