//! cliamp のカタログ系コマンド (providers / playlists / tracks / search / lyrics /
//! history / ローカルのプレイリスト編集) の窓口と TTL キャッシュ。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Map, Value};

use crate::client::CliampClient;
use crate::common::{monotonic_secs, Listeners};
use crate::protocol::{
    fold_text, is_spotify_error, is_spotify_owner_premium_required, parse_lyrics,
    parse_playlist_hits, parse_playlists, parse_providers, parse_tracks, spotify_quota_wait,
    track_key, Lyrics, PlaylistInfo, ProviderInfo, Response, Track, RECENTLY_PLAYED,
};

pub const LOCAL: &str = "local";

pub const PROVIDERS_TTL: f64 = 300.0;
pub const PLAYLISTS_TTL: f64 = 300.0;
pub const TRACKS_TTL: f64 = 300.0;
pub const LOCAL_TRACKS_TTL: f64 = 60.0;
pub const SEARCH_TTL: f64 = 600.0;
pub const LYRICS_TTL: f64 = 1800.0;
pub const LYRICS_MISS_TTL: f64 = 600.0;
pub const STICKY_FAILURE_TTL: f64 = 120.0;
const SWEEP_ENTRIES: usize = 256;
const SWEEP_SECONDS: f64 = 60.0;

pub fn sticky_failure_ttl(error: &str) -> f64 {
    if !is_spotify_error(error) {
        return 0.0;
    }
    if is_spotify_owner_premium_required(error) {
        return STICKY_FAILURE_TTL;
    }
    if let Some(wait) = spotify_quota_wait(error) {
        return if wait > 0.0 {
            wait.min(STICKY_FAILURE_TTL)
        } else {
            STICKY_FAILURE_TTL
        };
    }
    0.0
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum CacheKey {
    Providers,
    Playlists(String),
    Tracks(String, String),
    Search(String, String, usize),
    SearchPlaylists(String, String, usize),
    Lyrics(String, String, String),
    History(usize),
}

impl CacheKey {
    fn kind_str(&self) -> &'static str {
        match self {
            CacheKey::Providers => "providers",
            CacheKey::Playlists(_) => "playlists",
            CacheKey::Tracks(_, _) => "tracks",
            CacheKey::Search(_, _, _) => "search",
            CacheKey::SearchPlaylists(_, _, _) => "search_playlists",
            CacheKey::Lyrics(_, _, _) => "lyrics",
            CacheKey::History(_) => "history",
        }
    }

    fn session_provider(&self) -> Option<&str> {
        match self {
            CacheKey::Playlists(p)
            | CacheKey::Tracks(p, _)
            | CacheKey::Search(p, _, _)
            | CacheKey::SearchPlaylists(p, _, _) => Some(p.as_str()),
            _ => None,
        }
    }

    fn cap(&self) -> Option<usize> {
        match self {
            CacheKey::Search(_, _, _) | CacheKey::SearchPlaylists(_, _, _) => Some(200),
            CacheKey::Lyrics(_, _, _) => Some(300),
            CacheKey::Tracks(_, _) => Some(100),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum CachedVal {
    Providers(Vec<ProviderInfo>),
    Playlists(Vec<PlaylistInfo>),
    Tracks(Vec<Track>),
    Lyrics(Option<Lyrics>),
}

type FetchOutcome = Result<CachedVal, Response>;
type WaiterCb = Box<dyn FnOnce(FetchOutcome) + 'static>;

struct CatalogInner {
    client: CliampClient,
    cache: HashMap<CacheKey, (f64, u64, CachedVal)>,
    cache_seq: u64,
    waiting: HashMap<CacheKey, Rc<RefCell<Vec<WaiterCb>>>>,
    lane_latest: HashMap<String, CacheKey>,
    swept: f64,
    sessions: HashSet<String>,
    providers_again: bool,
    providers_listeners: Listeners<dyn Fn(&[ProviderInfo])>,
    provider_failures: HashMap<String, (f64, Response)>,
    track_hook: Option<Rc<dyn Fn(Vec<Track>) -> Vec<Track>>>,
}

#[derive(Clone)]
pub struct Catalog {
    inner: Rc<RefCell<CatalogInner>>,
}

impl Catalog {
    pub fn new(client: CliampClient) -> Self {
        Self {
            inner: Rc::new(RefCell::new(CatalogInner {
                client,
                cache: HashMap::new(),
                cache_seq: 0,
                waiting: HashMap::new(),
                lane_latest: HashMap::new(),
                swept: 0.0,
                sessions: HashSet::new(),
                providers_again: false,
                providers_listeners: Listeners::default(),
                provider_failures: HashMap::new(),
                track_hook: None,
            })),
        }
    }

    pub fn set_track_hook(&self, hook: Option<Rc<dyn Fn(Vec<Track>) -> Vec<Track>>>) {
        self.inner.borrow_mut().track_hook = hook;
    }

    pub fn add_providers_listener<F: Fn(&[ProviderInfo]) + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .providers_listeners
            .add(Box::new(f))
    }

    pub fn invalidate(&self, provider: Option<&str>) {
        let mut b = self.inner.borrow_mut();
        match provider {
            None => {
                b.cache.clear();
                b.sessions.clear();
                b.provider_failures.clear();
            }
            Some(p) => {
                b.provider_failures.remove(p);
                b.cache.retain(|k, _| k.session_provider() != Some(p));
            }
        }
    }

    pub fn session_changed(&self, provider: &str) {
        self.invalidate(Some(provider));
        let cancelled: Vec<WaiterCb> = {
            let mut b = self.inner.borrow_mut();
            let keys: Vec<CacheKey> = b
                .waiting
                .keys()
                .filter(|k| k.session_provider() == Some(provider))
                .cloned()
                .collect();
            let mut cbs = Vec::new();
            for k in keys {
                if let Some(w) = b.waiting.remove(&k) {
                    cbs.extend(w.borrow_mut().drain(..));
                }
            }
            b.cache.remove(&CacheKey::Providers);
            cbs
        };
        for cb in cancelled {
            glib::idle_add_local_once(move || cb(Err(Response::cancelled(""))));
        }
        self.refresh_providers();
    }

    pub fn provider_failure(&self, provider: &str) -> Option<Response> {
        let b = self.inner.borrow();
        let (exp, resp) = b.provider_failures.get(provider)?;
        if *exp <= monotonic_secs() {
            return None;
        }
        Some(resp.clone())
    }

    fn store_cache(inner: &mut CatalogInner, key: CacheKey, ttl: f64, val: CachedVal) {
        let now = monotonic_secs();
        inner.cache_seq += 1;
        let seq = inner.cache_seq;
        inner.cache.insert(key.clone(), (now + ttl, seq, val));
        if inner.cache.len() > SWEEP_ENTRIES || now - inner.swept > SWEEP_SECONDS {
            inner.swept = now;
            inner.cache.retain(|_, (exp, _, _)| *exp > now);
        }
        if let Some(cap) = key.cap() {
            let kind = key.kind_str();
            let mut same: Vec<(u64, CacheKey)> = inner
                .cache
                .iter()
                .filter(|(k, _)| k.kind_str() == kind)
                .map(|(k, (_, s, _))| (*s, k.clone()))
                .collect();
            if same.len() > cap {
                same.sort_by_key(|(s, _)| *s);
                for (_, old_k) in same.into_iter().take(inner.cache.len().saturating_sub(cap)) {
                    inner.cache.remove(&old_k);
                }
            }
        }
    }

    fn fetch_raw<P>(
        &self,
        key: CacheKey,
        ttl: f64,
        cmd: &'static str,
        fields: Map<String, Value>,
        force: bool,
        lane: Option<String>,
        miss_not_found_ttl: Option<f64>,
        parse: P,
        callback: WaiterCb,
    ) where
        P: Fn(&Map<String, Value>) -> CachedVal + 'static,
    {
        let now = monotonic_secs();
        let provider = key.session_provider().map(String::from);

        {
            let mut b = self.inner.borrow_mut();
            if let Some(ref p) = provider {
                if let Some((exp, resp)) = b.provider_failures.get(p).cloned() {
                    if force || exp <= now {
                        b.provider_failures.remove(p);
                    } else {
                        glib::idle_add_local_once(move || callback(Err(resp)));
                        return;
                    }
                }
            }
            if !force {
                if let Some((exp, _, val)) = b.cache.get(&key) {
                    if *exp > now {
                        let cloned = val.clone();
                        glib::idle_add_local_once(move || callback(Ok(cloned)));
                        return;
                    }
                }
            }
            if let Some(ref l) = lane {
                b.lane_latest.insert(l.clone(), key.clone());
            }
            if let Some(waiters) = b.waiting.get(&key) {
                waiters.borrow_mut().push(callback);
                return;
            }
            let waiters = Rc::new(RefCell::new(vec![callback]));
            b.waiting.insert(key.clone(), Rc::clone(&waiters));
            let client = b.client.clone();
            drop(b);

            let parse_rc = Rc::new(parse);
            self.send_fetch(
                client,
                key,
                ttl,
                cmd,
                fields,
                lane,
                miss_not_found_ttl,
                parse_rc,
                waiters,
            );
        }
    }

    fn send_fetch<P>(
        &self,
        client: CliampClient,
        key: CacheKey,
        ttl: f64,
        cmd: &'static str,
        fields: Map<String, Value>,
        lane: Option<String>,
        miss_not_found_ttl: Option<f64>,
        parse: Rc<P>,
        waiters: Rc<RefCell<Vec<WaiterCb>>>,
    ) where
        P: Fn(&Map<String, Value>) -> CachedVal + 'static,
    {
        let catalog = self.clone();
        let fields_retry = fields.clone();
        let lane_str = lane.clone();
        client.request(
            cmd,
            fields,
            None,
            lane.as_deref(),
            Some(Box::new(move |response: Response| {
                let is_same = catalog
                    .inner
                    .borrow()
                    .waiting
                    .get(&key)
                    .map(|w| Rc::ptr_eq(w, &waiters))
                    .unwrap_or(false);
                if !is_same {
                    return;
                }
                if response.kind == "cancelled" {
                    if let Some(ref l) = lane_str {
                        let is_latest = catalog
                            .inner
                            .borrow()
                            .lane_latest
                            .get(l)
                            .map(|k| k == &key)
                            .unwrap_or(false);
                        if is_latest {
                            let c = catalog.inner.borrow().client.clone();
                            catalog.send_fetch(
                                c,
                                key,
                                ttl,
                                cmd,
                                fields_retry,
                                lane_str,
                                miss_not_found_ttl,
                                parse,
                                waiters,
                            );
                            return;
                        }
                    }
                }

                let parsed_ok = if response.ok {
                    Some(parse(&response.data))
                } else {
                    None
                };
                let stale;
                let outcome: FetchOutcome;
                {
                    let mut b = catalog.inner.borrow_mut();
                    b.waiting.remove(&key);
                    stale = key == CacheKey::Providers && b.providers_again;
                    let provider = key.session_provider().map(String::from);
                    if let Some(val) = parsed_ok {
                        if ttl > 0.0 && !stale {
                            Self::store_cache(&mut b, key.clone(), ttl, val.clone());
                        }
                        if let Some(ref p) = provider {
                            b.provider_failures.remove(p);
                        }
                        outcome = Ok(val);
                    } else {
                        if let Some(ref p) = provider {
                            if p == "spotify" {
                                let sticky = sticky_failure_ttl(&response.error);
                                if sticky > 0.0 {
                                    b.provider_failures.insert(
                                        p.clone(),
                                        (monotonic_secs() + sticky, response.clone()),
                                    );
                                }
                            }
                        }
                        if response.error == "not found" {
                            if let Some(miss_ttl) = miss_not_found_ttl {
                                let val = CachedVal::Lyrics(None);
                                if miss_ttl > 0.0 {
                                    Self::store_cache(&mut b, key.clone(), miss_ttl, val.clone());
                                }
                                outcome = Ok(val);
                            } else {
                                outcome = Err(response);
                            }
                        } else {
                            outcome = Err(response);
                        }
                    }
                }

                let cbs: Vec<WaiterCb> = waiters.borrow_mut().drain(..).collect();
                for cb in cbs {
                    cb(outcome.clone());
                }
                catalog.after_fetch(&key, &outcome, stale);
            })),
        );
    }

    fn after_fetch(&self, key: &CacheKey, outcome: &FetchOutcome, stale: bool) {
        if *key == CacheKey::Providers {
            if stale {
                self.inner.borrow_mut().providers_again = false;
                self.refresh_providers();
            } else if let Ok(CachedVal::Providers(provs)) = outcome {
                let cbs = self.inner.borrow().providers_listeners.snapshot();
                for cb in cbs {
                    cb(provs);
                }
            }
        } else if outcome.is_ok() {
            if let Some(p) = key.session_provider() {
                if p == "spotify" {
                    self.session_started(p);
                }
            }
        }
    }

    fn session_started(&self, provider: &str) {
        let should_refresh = {
            let mut b = self.inner.borrow_mut();
            if b.sessions.contains(provider) {
                return;
            }
            b.sessions.insert(provider.to_string());
            let already_has = !b.waiting.contains_key(&CacheKey::Providers)
                && matches!(
                    b.cache.get(&CacheKey::Providers),
                    Some((_, _, CachedVal::Providers(list)))
                    if list.iter().any(|info| info.key == provider && !info.playback.is_empty())
                );
            if already_has {
                false
            } else {
                b.cache.remove(&CacheKey::Providers);
                true
            }
        };
        if should_refresh {
            self.refresh_providers();
        }
    }

    fn refresh_providers(&self) {
        {
            let mut b = self.inner.borrow_mut();
            if b.waiting.contains_key(&CacheKey::Providers) {
                b.providers_again = true;
                return;
            }
        }
        self.providers(true, |_| {});
    }

    fn parse_tracks_with_hook(&self, data: &Map<String, Value>) -> Vec<Track> {
        let tracks = parse_tracks(data);
        let hook = self.inner.borrow().track_hook.clone();
        match hook {
            Some(h) if !tracks.is_empty() => h(tracks),
            _ => tracks,
        }
    }

    // --- 読み取り API ---

    pub fn providers<F: FnOnce(Result<Vec<ProviderInfo>, Response>) + 'static>(
        &self,
        force: bool,
        callback: F,
    ) {
        self.fetch_raw(
            CacheKey::Providers,
            PROVIDERS_TTL,
            "providers",
            Map::new(),
            force,
            None,
            None,
            |d| CachedVal::Providers(parse_providers(d)),
            Box::new(move |res| match res {
                Ok(CachedVal::Providers(v)) => callback(Ok(v)),
                Err(e) => callback(Err(e)),
                _ => callback(Ok(Vec::new())),
            }),
        );
    }

    pub fn playlists<F: FnOnce(Result<Vec<PlaylistInfo>, Response>) + 'static>(
        &self,
        provider: &str,
        force: bool,
        callback: F,
    ) {
        let mut fields = Map::new();
        fields.insert("provider".to_string(), Value::String(provider.to_string()));
        let prov_owned = provider.to_string();
        self.fetch_raw(
            CacheKey::Playlists(provider.to_string()),
            PLAYLISTS_TTL,
            "playlists",
            fields,
            force,
            None,
            None,
            move |d| CachedVal::Playlists(parse_playlists(d, &prov_owned)),
            Box::new(move |res| match res {
                Ok(CachedVal::Playlists(v)) => callback(Ok(v)),
                Err(e) => callback(Err(e)),
                _ => callback(Ok(Vec::new())),
            }),
        );
    }

    pub fn local_playlists<F: FnOnce(Result<Vec<PlaylistInfo>, Response>) + 'static>(
        &self,
        force: bool,
        callback: F,
    ) {
        self.playlists(LOCAL, force, move |res| {
            callback(res.map(|list| {
                list.into_iter()
                    .filter(|info| info.id != RECENTLY_PLAYED)
                    .collect()
            }));
        });
    }

    pub fn tracks<F: FnOnce(Result<Vec<Track>, Response>) + 'static>(
        &self,
        provider: &str,
        id: &str,
        force: bool,
        callback: F,
    ) {
        let ttl = if provider == LOCAL {
            LOCAL_TRACKS_TTL
        } else {
            TRACKS_TTL
        };
        let mut fields = Map::new();
        fields.insert("provider".to_string(), Value::String(provider.to_string()));
        fields.insert("id".to_string(), Value::String(id.to_string()));
        let cat = self.clone();
        self.fetch_raw(
            CacheKey::Tracks(provider.to_string(), id.to_string()),
            ttl,
            "tracks",
            fields,
            force,
            None,
            None,
            move |d| CachedVal::Tracks(cat.parse_tracks_with_hook(d)),
            Box::new(move |res| match res {
                Ok(CachedVal::Tracks(v)) => callback(Ok(v)),
                Err(e) => callback(Err(e)),
                _ => callback(Ok(Vec::new())),
            }),
        );
    }

    pub fn search<F: FnOnce(Result<Vec<Track>, Response>) + 'static>(
        &self,
        provider: &str,
        query: &str,
        limit: usize,
        force: bool,
        lane: Option<&str>,
        callback: F,
    ) {
        let q = query.trim();
        if q.is_empty() {
            glib::idle_add_local_once(move || callback(Ok(Vec::new())));
            return;
        }
        let limit = limit.clamp(1, 50);
        let mut fields = Map::new();
        fields.insert("provider".to_string(), Value::String(provider.to_string()));
        fields.insert("query".to_string(), Value::String(q.to_string()));
        fields.insert("limit".to_string(), Value::from(limit as i64));
        let cat = self.clone();
        self.fetch_raw(
            CacheKey::Search(provider.to_string(), fold_text(q), limit),
            SEARCH_TTL,
            "search",
            fields,
            force,
            lane.map(String::from),
            None,
            move |d| CachedVal::Tracks(cat.parse_tracks_with_hook(d)),
            Box::new(move |res| match res {
                Ok(CachedVal::Tracks(v)) => callback(Ok(v)),
                Err(e) => callback(Err(e)),
                _ => callback(Ok(Vec::new())),
            }),
        );
    }

    pub fn search_playlists<F: FnOnce(Result<Vec<PlaylistInfo>, Response>) + 'static>(
        &self,
        provider: &str,
        query: &str,
        limit: usize,
        force: bool,
        lane: Option<&str>,
        callback: F,
    ) {
        let q = query.trim();
        if q.is_empty() {
            glib::idle_add_local_once(move || callback(Ok(Vec::new())));
            return;
        }
        let limit = limit.clamp(1, 30);
        let mut fields = Map::new();
        fields.insert("provider".to_string(), Value::String(provider.to_string()));
        fields.insert("query".to_string(), Value::String(q.to_string()));
        fields.insert("limit".to_string(), Value::from(limit as i64));
        self.fetch_raw(
            CacheKey::SearchPlaylists(provider.to_string(), fold_text(q), limit),
            SEARCH_TTL,
            "search_playlists",
            fields,
            force,
            lane.map(String::from),
            None,
            |d| CachedVal::Playlists(parse_playlist_hits(d)),
            Box::new(move |res| match res {
                Ok(CachedVal::Playlists(v)) => callback(Ok(v)),
                Err(e) => callback(Err(e)),
                _ => callback(Ok(Vec::new())),
            }),
        );
    }

    pub fn lyrics_result<F: FnOnce(Result<Option<Lyrics>, Response>) + 'static>(
        &self,
        artist: &str,
        title: &str,
        spotify_id: Option<&str>,
        force: bool,
        callback: F,
    ) {
        let mut fields = Map::new();
        if !artist.is_empty() {
            fields.insert("artist".to_string(), Value::String(artist.to_string()));
        }
        if !title.is_empty() {
            fields.insert("title".to_string(), Value::String(title.to_string()));
        }
        if let Some(sid) = spotify_id.filter(|s| !s.is_empty()) {
            fields.insert("path".to_string(), Value::String(format!("spotify:track:{sid}")));
        }
        self.fetch_raw(
            CacheKey::Lyrics(
                artist.to_string(),
                title.to_string(),
                spotify_id.unwrap_or("").to_string(),
            ),
            LYRICS_TTL,
            "lyrics",
            fields,
            force,
            None,
            Some(LYRICS_MISS_TTL),
            |d| CachedVal::Lyrics(Some(parse_lyrics(d))),
            Box::new(move |res| match res {
                Ok(CachedVal::Lyrics(v)) => callback(Ok(v)),
                Err(e) => callback(Err(e)),
                _ => callback(Ok(None)),
            }),
        );
    }

    pub fn history<F: FnOnce(Result<Vec<Track>, Response>) + 'static>(
        &self,
        limit: usize,
        force: bool,
        callback: F,
    ) {
        let mut fields = Map::new();
        fields.insert("limit".to_string(), Value::from(limit as i64));
        let cat = self.clone();
        self.fetch_raw(
            CacheKey::History(limit),
            0.0,
            "history",
            fields,
            force,
            None,
            None,
            move |d| CachedVal::Tracks(cat.parse_tracks_with_hook(d)),
            Box::new(move |res| match res {
                Ok(CachedVal::Tracks(v)) => callback(Ok(v)),
                Err(e) => callback(Err(e)),
                _ => callback(Ok(Vec::new())),
            }),
        );
    }

    // --- 再生と編集 ---

    pub fn load(
        &self,
        provider: &str,
        id: &str,
        index: usize,
        name: &str,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let mut fields = Map::new();
        fields.insert("provider".to_string(), Value::String(provider.to_string()));
        fields.insert("id".to_string(), Value::String(id.to_string()));
        fields.insert("index".to_string(), Value::from(index as i64));
        if !name.is_empty() {
            fields.insert("name".to_string(), Value::String(name.to_string()));
        }
        self.inner
            .borrow()
            .client
            .request("load_provider", fields, None, None, callback);
    }

    fn edit(
        &self,
        cmd: &str,
        name: &str,
        mut fields: Map<String, Value>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        fields.insert("name".to_string(), Value::String(name.to_string()));
        let cat = self.clone();
        let name_owned = name.to_string();
        self.inner.borrow().client.request(
            cmd,
            fields,
            None,
            None,
            Some(Box::new(move |resp: Response| {
                if resp.ok {
                    cat.invalidate(Some(LOCAL));
                    cat.inner
                        .borrow_mut()
                        .cache
                        .remove(&CacheKey::Tracks(LOCAL.to_string(), name_owned));
                }
                if let Some(cb) = callback {
                    cb(resp);
                }
            })),
        );
    }

    pub fn playlist_add(
        &self,
        name: &str,
        tracks: &[Track],
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let mut fields = Map::new();
        fields.insert(
            "tracks".to_string(),
            Value::Array(tracks.iter().map(Track::to_wire).collect()),
        );
        self.edit("playlist_add", name, fields, callback);
    }

    pub fn playlist_delete(
        &self,
        name: &str,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        self.edit("playlist_delete", name, Map::new(), callback);
    }

    pub fn playlist_remove_track(
        &self,
        name: &str,
        index: usize,
        path: Option<&str>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let mut fields = Map::new();
        fields.insert("index".to_string(), Value::from(index as i64));
        if let Some(p) = path.filter(|s| !s.is_empty()) {
            fields.insert("path".to_string(), Value::String(p.to_string()));
        }
        self.edit("playlist_remove_track", name, fields, callback);
    }

    // --- ライブラリの検索 ---

    pub fn search_library<F: FnOnce(Result<Vec<Track>, Response>) + 'static>(
        &self,
        query: &str,
        limit: usize,
        callback: F,
    ) {
        let terms: Vec<String> = fold_text(query)
            .split_whitespace()
            .map(String::from)
            .collect();
        if terms.is_empty() {
            glib::idle_add_local_once(move || callback(Ok(Vec::new())));
            return;
        }

        struct State {
            pools: HashMap<String, Vec<Track>>,
            list_order: Vec<String>,
            failures: Vec<Response>,
            pending: usize,
            callback: Option<Box<dyn FnOnce(Result<Vec<Track>, Response>) + 'static>>,
            terms: Vec<String>,
            limit: usize,
        }

        let st = Rc::new(RefCell::new(State {
            pools: HashMap::new(),
            list_order: Vec::new(),
            failures: Vec::new(),
            pending: 2,
            callback: Some(Box::new(callback)),
            terms,
            limit,
        }));

        let finish_one = |st: &Rc<RefCell<State>>| {
            let result = {
                let mut s = st.borrow_mut();
                s.pending = s.pending.saturating_sub(1);
                if s.pending > 0 {
                    return;
                }
                let res = if s.pools.is_empty() && !s.failures.is_empty() {
                    Err(s.failures[0].clone())
                } else {
                    let mut ordered = s.pools.get("history").cloned().unwrap_or_default();
                    for lid in &s.list_order {
                        if let Some(list) = s.pools.get(&format!("list:{lid}")) {
                            ordered.extend(list.iter().cloned());
                        }
                    }
                    Ok(rank_tracks(&ordered, &s.terms, s.limit))
                };
                s.callback.take().map(|cb| (cb, res))
            };
            if let Some((cb, res)) = result {
                cb(res);
            }
        };

        let st_h = Rc::clone(&st);
        self.history(200, false, move |res| {
            match res {
                Ok(tracks) => {
                    st_h.borrow_mut().pools.insert("history".to_string(), tracks);
                }
                Err(e) => {
                    st_h.borrow_mut().failures.push(e);
                }
            }
            finish_one(&st_h);
        });

        let st_p = Rc::clone(&st);
        let cat = self.clone();
        self.playlists(LOCAL, false, move |res| {
            match res {
                Err(e) => {
                    st_p.borrow_mut().failures.push(e);
                    finish_one(&st_p);
                }
                Ok(lists) => {
                    let lists: Vec<PlaylistInfo> = lists
                        .into_iter()
                        .filter(|i| i.id != RECENTLY_PLAYED)
                        .collect();
                    {
                        let mut s = st_p.borrow_mut();
                        for info in &lists {
                            s.list_order.push(info.id.clone());
                        }
                        s.pending += lists.len();
                    }
                    for info in lists {
                        let st_t = Rc::clone(&st_p);
                        let id_owned = info.id.clone();
                        cat.tracks(LOCAL, &info.id, false, move |r| {
                            if let Ok(tracks) = r {
                                st_t.borrow_mut()
                                    .pools
                                    .insert(format!("list:{id_owned}"), tracks);
                            }
                            finish_one(&st_t);
                        });
                    }
                    finish_one(&st_p);
                }
            }
        });
    }
}

fn rank_tracks(tracks: &[Track], terms: &[String], limit: usize) -> Vec<Track> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut scored: Vec<(u8, usize, Track)> = Vec::new();
    for (order, track) in tracks.iter().enumerate() {
        let key = track_key(Some(track));
        if !seen.insert(key) {
            continue;
        }
        let title = fold_text(&track.display_title());
        let artist = fold_text(&track.artist);
        let album = fold_text(&track.album);
        let haystack = format!("{title} {artist} {album}");
        if !terms.iter().all(|t| haystack.contains(t.as_str())) {
            continue;
        }
        let first = &terms[0];
        let score = if title.starts_with(first.as_str()) {
            0
        } else if title.contains(first.as_str()) {
            1
        } else if artist.contains(first.as_str()) {
            2
        } else {
            3
        };
        scored.push((score, order, track.clone()));
    }
    scored.sort_by_key(|(s, o, _)| (*s, *o));
    scored.into_iter().take(limit).map(|(_, _, t)| t).collect()
}
