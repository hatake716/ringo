//! Radio Browser (radio-browser.info) から局の一覧を取る。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;

use crate::common::{log, monotonic_secs, VERSION};
use crate::protocol::Track;

pub const BASE_URL: &str = "https://de1.api.radio-browser.info/json";
pub const TIMEOUT: f64 = 10.0;
pub const CACHE_TTL: f64 = 1800.0;
pub const SEARCH_TTL: f64 = 600.0;
const CACHE_SWEEP: usize = 64;
const SEARCH_CACHE_MAX: usize = 100;

pub fn fetch_json(url: &str, timeout: f64) -> Result<Value, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs_f64(timeout))
        .build();
    let resp = agent
        .get(url)
        .set("User-Agent", &format!("cliamp-music/{VERSION}"))
        .set("Accept", "application/json")
        .call()
        .map_err(|e| describe_ureq_error(&e))?;
    resp.into_json::<Value>()
        .map_err(|_| "Radio Browser の応答を読めません".to_string())
}

fn describe_ureq_error(err: &ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, _) => {
            format!("Radio Browser が応答しませんでした (HTTP {code})")
        }
        ureq::Error::Transport(t) => {
            let msg = t.to_string();
            if msg.contains("timed out") || msg.contains("Timeout") {
                "Radio Browser の応答が時間内にありませんでした".to_string()
            } else {
                "Radio Browser に接続できません".to_string()
            }
        }
    }
}

pub fn parse_stations(data: &Value) -> Vec<Track> {
    let Some(arr) = data.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let url_resolved = obj
            .get("url_resolved")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let url_raw = obj.get("url").and_then(Value::as_str).unwrap_or("").trim();
        let url = if !url_resolved.is_empty() {
            url_resolved
        } else {
            url_raw
        };
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if (!url.starts_with("http://") && !url.starts_with("https://")) || name.is_empty() {
            continue;
        }
        let name_key = name.to_lowercase();
        if !seen_urls.insert(url.to_string()) || !seen_names.insert(name_key) {
            continue;
        }
        let favicon = obj
            .get("favicon")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let favicon = if favicon.starts_with("http://") || favicon.starts_with("https://") {
            favicon
        } else {
            ""
        };
        let bitrate = obj
            .get("bitrate")
            .and_then(Value::as_i64)
            .filter(|&b| b > 0)
            .unwrap_or(0);
        let tags: String = obj
            .get("tags")
            .and_then(Value::as_str)
            .unwrap_or("")
            .split(',')
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(",");

        let mut meta = BTreeMap::new();
        if !favicon.is_empty() {
            meta.insert("art".to_string(), favicon.to_string());
        }
        if let Some(country) = obj
            .get("country")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta.insert("radio.country".to_string(), country.to_string());
        }
        if let Some(cc) = obj
            .get("countrycode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta.insert("radio.countrycode".to_string(), cc.to_uppercase());
        }
        if !tags.is_empty() {
            meta.insert("radio.tags".to_string(), tags);
        }
        if let Some(codec) = obj
            .get("codec")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta.insert("radio.codec".to_string(), codec.to_string());
        }
        if bitrate > 0 {
            meta.insert("radio.bitrate".to_string(), bitrate.to_string());
        }
        if let Some(hp) = obj
            .get("homepage")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta.insert("radio.homepage".to_string(), hp.to_string());
        }

        out.push(Track {
            path: url.to_string(),
            title: name,
            stream: true,
            live: true,
            meta,
            ..Default::default()
        });
    }
    out
}

pub fn station_subtitle(track: &Track) -> String {
    let mut parts = Vec::new();
    let country = track.meta_get("radio.country");
    if !country.is_empty() {
        parts.push(country.to_string());
    }
    let tags = track.meta_get("radio.tags");
    if let Some(first) = tags.split(',').next().filter(|s| !s.is_empty()) {
        parts.push(first.to_string());
    }
    let bitrate = track.meta_get("radio.bitrate");
    if !bitrate.is_empty() {
        parts.push(format!("{bitrate} kbps"));
    }
    parts.join(" · ")
}

type StationsCb = Box<dyn FnOnce(Result<Vec<Track>, String>) + 'static>;

struct RadioInner {
    base_url: String,
    cache: HashMap<String, (f64, u64, Vec<Track>)>,
    seq: u64,
    waiting: HashMap<String, Vec<StationsCb>>,
}

#[derive(Clone)]
pub struct RadioBrowser {
    inner: Rc<RefCell<RadioInner>>,
}

impl RadioBrowser {
    pub fn new(base_url: Option<&str>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(RadioInner {
                base_url: base_url
                    .unwrap_or(BASE_URL)
                    .trim_end_matches('/')
                    .to_string(),
                cache: HashMap::new(),
                seq: 0,
                waiting: HashMap::new(),
            })),
        }
    }

    pub fn top<F: FnOnce(Result<Vec<Track>, String>) + 'static>(&self, limit: usize, cb: F) {
        let url = format!(
            "{}/stations/topvote/{}?hidebroken=true",
            self.inner.borrow().base_url,
            limit
        );
        self.get_url(url, CACHE_TTL, Box::new(cb));
    }

    pub fn by_country<F: FnOnce(Result<Vec<Track>, String>) + 'static>(
        &self,
        code: &str,
        limit: usize,
        cb: F,
    ) {
        let code_enc = utf8_percent_encode(&code.trim().to_uppercase(), NON_ALPHANUMERIC).to_string();
        let url = format!(
            "{}/stations/bycountrycodeexact/{code_enc}?order=votes&reverse=true&limit={limit}&hidebroken=true",
            self.inner.borrow().base_url
        );
        self.get_url(url, CACHE_TTL, Box::new(cb));
    }

    pub fn search<F: FnOnce(Result<Vec<Track>, String>) + 'static>(
        &self,
        query: &str,
        limit: usize,
        cb: F,
    ) {
        let q = query.trim();
        if q.is_empty() {
            glib::idle_add_local_once(move || cb(Ok(Vec::new())));
            return;
        }
        let q_enc = utf8_percent_encode(q, NON_ALPHANUMERIC).to_string();
        let url = format!(
            "{}/stations/byname/{q_enc}?limit={limit}&order=votes&reverse=true&hidebroken=true",
            self.inner.borrow().base_url
        );
        self.get_url(url, SEARCH_TTL, Box::new(cb));
    }

    fn get_url(&self, url: String, ttl: f64, cb: StationsCb) {
        {
            let mut b = self.inner.borrow_mut();
            if let Some((exp, _, tracks)) = b.cache.get(&url) {
                if *exp > monotonic_secs() {
                    let cloned = tracks.clone();
                    glib::idle_add_local_once(move || cb(Ok(cloned)));
                    return;
                }
            }
            if let Some(waiters) = b.waiting.get_mut(&url) {
                waiters.push(cb);
                return;
            }
            b.waiting.insert(url.clone(), vec![cb]);
        }

        let weak = Rc::downgrade(&self.inner);
        struct SendWeak(std::rc::Weak<RefCell<RadioInner>>);
        unsafe impl Send for SendWeak {}
        let holder = SendWeak(weak);
        let url_work = url.clone();

        let _ = thread::Builder::new()
            .name("radio-browser".to_string())
            .spawn(move || {
                let result = match fetch_json(&url_work, TIMEOUT) {
                    Ok(v) => Ok(parse_stations(&v)),
                    Err(e) => {
                        log(&format!("Radio Browser: {url_work}: {e}"));
                        Err(e)
                    }
                };
                glib::idle_add_once(move || {
                    let h = holder;
                    let Some(rc) = h.0.upgrade() else {
                        return;
                    };
                    let waiters = {
                        let mut b = rc.borrow_mut();
                        if let Ok(ref tracks) = result {
                            let now = monotonic_secs();
                            b.seq += 1;
                            let seq = b.seq;
                            b.cache.insert(url_work.clone(), (now + ttl, seq, tracks.clone()));
                            if b.cache.len() > CACHE_SWEEP {
                                b.cache.retain(|_, (exp, _, _)| *exp > now);
                                let mut searches: Vec<(u64, String)> = b
                                    .cache
                                    .iter()
                                    .filter(|(k, _)| k.contains("/stations/byname/"))
                                    .map(|(k, (_, s, _))| (*s, k.clone()))
                                    .collect();
                                if searches.len() > SEARCH_CACHE_MAX {
                                    searches.sort_by_key(|(s, _)| *s);
                                    for (_, old_k) in searches
                                        .into_iter()
                                        .take(b.cache.len().saturating_sub(SEARCH_CACHE_MAX))
                                    {
                                        b.cache.remove(&old_k);
                                    }
                                }
                            }
                        }
                        b.waiting.remove(&url_work).unwrap_or_default()
                    };
                    for w in waiters {
                        w(result.clone());
                    }
                });
            });
    }
}
