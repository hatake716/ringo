//! Asynchronous album art resolution, Spotify oEmbed fallback, and on-disk caching.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gio::prelude::*;
use sha2::{Digest, Sha256};
use soup::prelude::*;

const FAIL_TTL_US: i64 = 60_000_000;

/// Normalize Spotify's 404-returning `open.spotify.com/image/<id>` URLs to `i.scdn.co/image/<id>`.
pub fn normalize_art_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(rest) = trimmed
        .strip_prefix("https://open.spotify.com/image/")
        .or_else(|| trimmed.strip_prefix("http://open.spotify.com/image/"))
    {
        let id_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_hexdigit())
            .count();
        if id_len > 0 {
            return format!("https://i.scdn.co/image/{rest}");
        }
    }
    if let Some(id) = trimmed.strip_prefix("spotify:image:") {
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("https://i.scdn.co/image/{id}");
        }
    }
    trimmed.to_string()
}

fn is_valid_spotify_id(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Extract a canonical `https://open.spotify.com/{track|episode}/{id}` URL from MPRIS metadata.
pub fn extract_spotify_web_url(track_url: &str, track_id: Option<&str>) -> String {
    for candidate in [Some(track_url), track_id].into_iter().flatten() {
        let s = candidate.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(rest) = s.strip_prefix("spotify:") {
            let mut parts = rest.splitn(3, ':');
            if let (Some(kind), Some(id), None) = (parts.next(), parts.next(), parts.next()) {
                if (kind == "track" || kind == "episode") && is_valid_spotify_id(id) {
                    return format!("https://open.spotify.com/{kind}/{id}");
                }
            }
        }
        if let Some(rest) = s
            .strip_prefix("https://open.spotify.com/")
            .or_else(|| s.strip_prefix("http://open.spotify.com/"))
            .or_else(|| s.strip_prefix("https://play.spotify.com/"))
            .or_else(|| s.strip_prefix("http://play.spotify.com/"))
        {
            let mut path = rest;
            if let Some(idx) = path.find(|c| c == '?' || c == '#') {
                path = &path[..idx];
            }
            let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            let mut i = 0;
            if i < segs.len() && segs[i].starts_with("intl-") {
                i += 1;
            }
            if i < segs.len() && (segs[i] == "embed" || segs[i] == "embed-podcast") {
                i += 1;
            }
            if i + 1 < segs.len() {
                let kind = segs[i];
                let id = segs[i + 1];
                if (kind == "track" || kind == "episode") && is_valid_spotify_id(id) {
                    return format!("https://open.spotify.com/{kind}/{id}");
                }
            }
        }
        if let Some(rest) = s.strip_prefix("/com/spotify/") {
            let mut parts = rest.split('/');
            if let (Some(kind), Some(id)) = (parts.next(), parts.next()) {
                if (kind == "track" || kind == "episode") && is_valid_spotify_id(id) {
                    return format!("https://open.spotify.com/{kind}/{id}");
                }
            }
        }
    }
    String::new()
}

pub type ArtCallback = Box<dyn FnOnce(Option<String>)>;

struct ResolverInner {
    session: Option<soup::Session>,
    cache_dir: PathBuf,
    cache: HashMap<String, String>,
    pending: HashMap<String, Vec<ArtCallback>>,
    failed: HashMap<String, i64>,
    destroyed: bool,
}

#[derive(Clone)]
pub struct ArtResolver {
    inner: Rc<RefCell<ResolverInner>>,
}

impl ArtResolver {
    pub fn new() -> Self {
        Self::with_cache_dir(glib::user_cache_dir().join("notchnux").join("art"))
    }

    fn with_cache_dir(cache_dir: PathBuf) -> Self {
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            eprintln!("NotchNux: Failed to create album art cache dir: {err}");
        }
        let session = soup::Session::builder().timeout(15).build();
        Self {
            inner: Rc::new(RefCell::new(ResolverInner {
                session: Some(session),
                cache_dir,
                cache: HashMap::new(),
                pending: HashMap::new(),
                failed: HashMap::new(),
                destroyed: false,
            })),
        }
    }

    pub fn destroy(&self) {
        let mut st = self.inner.borrow_mut();
        st.destroyed = true;
        if let Some(s) = st.session.take() {
            s.abort();
        }
        st.pending.clear();
    }

    pub fn load_album_art<F>(&self, url: &str, spotify_url: &str, cb: F)
    where
        F: FnOnce(Option<String>) + 'static,
    {
        let norm = normalize_art_url(url);
        let spotify = spotify_url.to_string();
        if norm.is_empty() && spotify.is_empty() {
            cb(None);
            return;
        }
        if !norm.is_empty() {
            let resolver = self.clone();
            let cb_cell = Rc::new(RefCell::new(Some(cb)));
            self.resolve_url(&norm, move |path| {
                if let Some(path) = path {
                    if let Some(f) = cb_cell.borrow_mut().take() {
                        f(Some(path));
                    }
                } else if !spotify.is_empty() && !resolver.inner.borrow().destroyed {
                    resolver.resolve_spotify_oembed(&spotify, move |p| {
                        if let Some(f) = cb_cell.borrow_mut().take() {
                            f(p);
                        }
                    });
                } else if let Some(f) = cb_cell.borrow_mut().take() {
                    f(None);
                }
            });
            return;
        }
        self.resolve_spotify_oembed(&spotify, cb);
    }

    fn is_valid_art_file(path: &std::path::Path) -> bool {
        path.is_file() && std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false)
    }

    fn is_failed(self_inner: &mut ResolverInner, key: &str) -> bool {
        let Some(&exp) = self_inner.failed.get(key) else {
            return false;
        };
        if glib::monotonic_time() < exp {
            return true;
        }
        self_inner.failed.remove(key);
        false
    }

    fn mark_failed(&self, key: &str) {
        if key.is_empty() {
            return;
        }
        self.inner
            .borrow_mut()
            .failed
            .insert(key.to_string(), glib::monotonic_time() + FAIL_TTL_US);
    }

    fn finish_resolve(&self, key: &str, path: Option<String>) {
        let callbacks = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed {
                st.pending.remove(key);
                return;
            }
            if let Some(ref p) = path {
                st.cache.insert(key.to_string(), p.clone());
            }
            st.pending.remove(key).unwrap_or_default()
        };
        for cb in callbacks {
            cb(path.clone());
        }
    }

    fn resolve_spotify_oembed<F>(&self, spotify_url: &str, cb: F)
    where
        F: FnOnce(Option<String>) + 'static,
    {
        let session = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.session.is_none() || spotify_url.is_empty() {
                drop(st);
                cb(None);
                return;
            }
            if let Some(cached) = st.cache.get(spotify_url).cloned() {
                if Self::is_valid_art_file(std::path::Path::new(&cached)) {
                    drop(st);
                    cb(Some(cached));
                    return;
                }
                st.cache.remove(spotify_url);
            }
            if Self::is_failed(&mut st, spotify_url) {
                drop(st);
                cb(None);
                return;
            }
            if let Some(list) = st.pending.get_mut(spotify_url) {
                list.push(Box::new(cb));
                return;
            }
            st.pending.insert(spotify_url.to_string(), vec![Box::new(cb)]);
            st.session.clone().unwrap()
        };

        let encoded = percent_encoding::utf8_percent_encode(
            spotify_url,
            percent_encoding::NON_ALPHANUMERIC,
        );
        let oembed_url = format!("https://open.spotify.com/oembed?url={encoded}");
        let Ok(msg) = soup::Message::new("GET", &oembed_url) else {
            self.mark_failed(spotify_url);
            self.finish_resolve(spotify_url, None);
            return;
        };

        let resolver = self.clone();
        let key = spotify_url.to_string();
        let msg_clone = msg.clone();
        session.send_and_read_async(
            &msg,
            glib::Priority::DEFAULT,
            gio::Cancellable::NONE,
            move |res| {
                if resolver.inner.borrow().destroyed {
                    resolver.finish_resolve(&key, None);
                    return;
                }
                let thumb_url = match res {
                    Ok(bytes)
                        if msg_clone.status() == soup::Status::Ok && !bytes.is_empty() =>
                    {
                        std::str::from_utf8(bytes.as_ref())
                            .ok()
                            .and_then(|txt| serde_json::from_str::<serde_json::Value>(txt).ok())
                            .and_then(|v| v.get("thumbnail_url")?.as_str().map(str::to_string))
                            .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                            .unwrap_or_default()
                    }
                    _ => String::new(),
                };
                if thumb_url.is_empty() {
                    resolver.mark_failed(&key);
                    resolver.finish_resolve(&key, None);
                    return;
                }
                let r2 = resolver.clone();
                let key2 = key.clone();
                resolver.resolve_url(&thumb_url, move |path| {
                    if path.is_none() {
                        r2.mark_failed(&key2);
                    }
                    r2.finish_resolve(&key2, path);
                });
            },
        );
    }

    pub fn resolve_url<F>(&self, raw_url: &str, cb: F)
    where
        F: FnOnce(Option<String>) + 'static,
    {
        let url = normalize_art_url(raw_url);
        if url.is_empty() || self.inner.borrow().destroyed {
            cb(None);
            return;
        }
        if url.starts_with("file://") {
            let file = gio::File::for_uri(&url);
            let res = file
                .path()
                .filter(|p| Self::is_valid_art_file(p))
                .map(|p| p.to_string_lossy().into_owned());
            cb(res);
            return;
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            cb(None);
            return;
        }

        let (session, target_path) = {
            let mut st = self.inner.borrow_mut();
            if st.destroyed || st.session.is_none() {
                drop(st);
                cb(None);
                return;
            }
            if let Some(cached) = st.cache.get(&url).cloned() {
                if Self::is_valid_art_file(std::path::Path::new(&cached)) {
                    drop(st);
                    cb(Some(cached));
                    return;
                }
                st.cache.remove(&url);
            }
            if Self::is_failed(&mut st, &url) {
                drop(st);
                cb(None);
                return;
            }
            if let Some(list) = st.pending.get_mut(&url) {
                list.push(Box::new(cb));
                return;
            }
            let mut hasher = Sha256::new();
            hasher.update(url.as_bytes());
            let hex: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let target = st.cache_dir.join(format!("{hex}.img"));
            if Self::is_valid_art_file(&target) {
                let p = target.to_string_lossy().into_owned();
                st.cache.insert(url.clone(), p.clone());
                drop(st);
                cb(Some(p));
                return;
            }
            st.pending.insert(url.clone(), vec![Box::new(cb)]);
            (st.session.clone().unwrap(), target)
        };

        let Ok(msg) = soup::Message::new("GET", &url) else {
            self.mark_failed(&url);
            self.finish_resolve(&url, None);
            return;
        };

        let resolver = self.clone();
        let url_key = url.clone();
        let msg_clone = msg.clone();
        let target = gio::File::for_path(&target_path);
        let target_str = target_path.to_string_lossy().into_owned();
        session.send_and_read_async(
            &msg,
            glib::Priority::DEFAULT,
            gio::Cancellable::NONE,
            move |res| {
                if resolver.inner.borrow().destroyed {
                    resolver.finish_resolve(&url_key, None);
                    return;
                }
                let Ok(bytes) = res else {
                    resolver.mark_failed(&url_key);
                    resolver.finish_resolve(&url_key, None);
                    return;
                };
                // soup3 0.7's content_type() takes ownership of a string
                // borrowed from the message. Read a copy of the header instead.
                let content_type = msg_clone
                    .response_headers()
                    .and_then(|headers| headers.one("Content-Type"));
                let is_image = content_type.is_none_or(|value| {
                    value.split_once('/')
                        .is_some_and(|(kind, _)| kind.trim().eq_ignore_ascii_case("image"))
                });
                if msg_clone.status() != soup::Status::Ok || bytes.is_empty() || !is_image {
                    resolver.mark_failed(&url_key);
                    resolver.finish_resolve(&url_key, None);
                    return;
                }
                target.replace_contents_async(
                    bytes,
                    None,
                    false,
                    gio::FileCreateFlags::REPLACE_DESTINATION,
                    gio::Cancellable::NONE,
                    move |res| {
                        resolver.finish_resolve(&url_key, res.ok().map(|_| target_str));
                    },
                );
            },
        );
    }
}

impl Default for ArtResolver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_image_then_reuses_the_completed_disk_cache() {
        const IMAGE: &[u8] =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><circle r="1"/></svg>"#;

        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let cache = tempfile::tempdir().unwrap();
                let server = soup::Server::builder().build();
                server.add_handler(Some("/cover"), |_, message, _, _| {
                    message.set_status(200, None);
                    message.set_response(Some("image/svg+xml"), soup::MemoryUse::Copy, IMAGE);
                });
                server
                    .listen_local(0, soup::ServerListenOptions::IPV4_ONLY)
                    .unwrap();
                let url = format!("http://127.0.0.1:{}/cover?size=1", server.uris()[0].port());

                let resolve = || {
                    let resolver = ArtResolver::with_cache_dir(cache.path().to_path_buf());
                    let url = url.clone();
                    let request = gio::GioFuture::new(&resolver, move |resolver, _, done| {
                        resolver.load_album_art(&url, "", move |path| done.resolve(path));
                    });
                    context
                        .block_on(glib::future_with_timeout(
                            std::time::Duration::from_secs(30),
                            request,
                        ))
                        .expect("artwork callback")
                };
                let path = PathBuf::from(resolve().expect("downloaded cover"));
                assert_eq!(path.parent(), Some(cache.path()));
                assert_eq!(std::fs::read(&path).unwrap(), IMAGE);
                assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 1);

                soup::prelude::ServerExt::disconnect(&server);
                let cached = PathBuf::from(resolve().expect("cover available offline"));
                assert_eq!(cached, path);
            })
            .unwrap();
    }

    #[test]
    fn normalizes_spotify_image_urls() {
        assert_eq!(
            normalize_art_url("https://open.spotify.com/image/ab67616d00001e02123456"),
            "https://i.scdn.co/image/ab67616d00001e02123456"
        );
        assert_eq!(
            normalize_art_url("spotify:image:ab67616d00001e02123456"),
            "https://i.scdn.co/image/ab67616d00001e02123456"
        );
    }

    #[test]
    fn extracts_spotify_web_urls() {
        assert_eq!(
            extract_spotify_web_url("", Some("spotify:track:4cOdK2wGLETKBW3PvgPWqT")),
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"
        );
        assert_eq!(
            extract_spotify_web_url(
                "https://open.spotify.com/intl-ja/track/4cOdK2wGLETKBW3PvgPWqT?si=abc",
                None
            ),
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"
        );
        assert_eq!(
            extract_spotify_web_url("", Some("/com/spotify/episode/4cOdK2wGLETKBW3PvgPWqT")),
            "https://open.spotify.com/episode/4cOdK2wGLETKBW3PvgPWqT"
        );
    }
}
