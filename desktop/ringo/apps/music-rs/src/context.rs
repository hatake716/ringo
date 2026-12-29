//! AppContext: 部品の束と、ページから使う共通の操作。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::thread;

use adw::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use serde_json::{Map, Value};

use crate::album::{can_resolve_album, resolve_album};
use crate::artwork::ArtworkLoader;
use crate::catalog::Catalog;
use crate::charts::TopCharts;
use crate::client::CliampClient;
use crate::common::{log, Listeners};
use crate::protocol::{
    mix_url, playback_error_headline, public_playlist_key, valid_playlist_name, PlaylistInfo,
    ProviderInfo, Response, Source, Track, RECENTLY_PLAYED, STALE,
};
use crate::radio::RadioBrowser;
use crate::spotify_import::{default_index_path, ImportIndex, ImportRecord};
use crate::state::GuiState;
use crate::store::PlayerStore;
use crate::youtube_account;

pub const UNSUPPORTED_TEXT: &str = "この cliamp は拡張 IPC に対応していません";

#[derive(Clone, Debug, Default)]
pub struct NavParams {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub query: String,
    pub playlist_info: Option<PlaylistInfo>,
}

fn title_of(track: &Track) -> String {
    let title = track.display_title();
    if title.chars().count() <= 40 {
        title
    } else {
        let cut: String = title.chars().take(39).collect();
        format!("{cut}…")
    }
}

fn menu_label(text: &str) -> String {
    text.replace('_', "__")
}

struct WindowHooks {
    window: Option<adw::ApplicationWindow>,
    navigate: Option<Box<dyn Fn(&str, NavParams)>>,
    toast: Option<Box<dyn Fn(&str, Option<&str>) -> Option<adw::Toast>>>,
    toggle_panel: Option<Box<dyn Fn(&str)>>,
    show_fullscreen: Option<Box<dyn Fn(bool)>>,
    open_miniplayer: Option<Box<dyn Fn()>>,
    open_equalizer: Option<Box<dyn Fn()>>,
}

struct ContextInner {
    pub client: CliampClient,
    pub store: PlayerStore,
    pub catalog: Catalog,
    pub artwork: ArtworkLoader,
    pub radio: RadioBrowser,
    pub state: Rc<RefCell<GuiState>>,
    pub imports: Rc<RefCell<ImportIndex>>,
    pub charts: TopCharts,
    pub local_playlists: Vec<String>,
    pub local_playlists_loaded: bool,
    pub provider_names: HashMap<String, String>,
    pub provider_playback: HashMap<String, String>,
    pub spotify_imports_busy: HashSet<String>,
    pub pending_account_saves: HashSet<(String, String)>,
    pub spotify_playback_connecting: bool,
    pub sync_timer: Option<glib::SourceId>,
    pub hooks: WindowHooks,
    pub local_playlists_listeners: Listeners<dyn Fn()>,
    pub providers_listeners: Listeners<dyn Fn()>,
    pub saved_playlists_listeners: Listeners<dyn Fn()>,
    pub account_playlists_listeners: Listeners<dyn Fn(&str)>,
    pub integrations_listeners: Listeners<dyn Fn()>,
    pub youtube_playlists: Vec<PlaylistInfo>,
    pub youtube_playlists_token: u64,
    pub youtube_playlists_listeners: Listeners<dyn Fn()>,
}

#[derive(Clone)]
pub struct AppContext {
    inner: Rc<RefCell<ContextInner>>,
}

impl AppContext {
    pub fn new(socket_path: Option<String>) -> Self {
        let client = CliampClient::new(socket_path);
        let store = PlayerStore::new(client.clone());
        let catalog = Catalog::new(client.clone());
        let artwork = ArtworkLoader::new(None);
        let radio = RadioBrowser::new(None);
        let state = Rc::new(RefCell::new(GuiState::new(None)));
        let index_path = default_index_path(Some(state.borrow().path()));
        let imports = Rc::new(RefCell::new(ImportIndex::new(Some(index_path))));
        let charts = TopCharts::new();

        {
            let imp_cat = Rc::clone(&imports);
            catalog.set_track_hook(Some(Rc::new(move |tracks| {
                imp_cat.borrow_mut().restore_all(tracks)
            })));
            let imp_st = Rc::clone(&imports);
            store.set_track_hook(Some(Rc::new(move |track| {
                imp_st.borrow_mut().restore(track)
            })));
        }

        let ctx = Self {
            inner: Rc::new(RefCell::new(ContextInner {
                client,
                store: store.clone(),
                catalog: catalog.clone(),
                artwork,
                radio,
                state,
                imports,
                charts,
                local_playlists: Vec::new(),
                local_playlists_loaded: false,
                provider_names: HashMap::new(),
                provider_playback: HashMap::new(),
                spotify_imports_busy: HashSet::new(),
                pending_account_saves: HashSet::new(),
                spotify_playback_connecting: false,
                sync_timer: None,
                hooks: WindowHooks {
                    window: None,
                    navigate: None,
                    toast: None,
                    toggle_panel: None,
                    show_fullscreen: None,
                    open_miniplayer: None,
                    open_equalizer: None,
                },
                local_playlists_listeners: Listeners::default(),
                providers_listeners: Listeners::default(),
                saved_playlists_listeners: Listeners::default(),
                account_playlists_listeners: Listeners::default(),
                integrations_listeners: Listeners::default(),
                youtube_playlists: Vec::new(),
                youtube_playlists_token: 0,
                youtube_playlists_listeners: Listeners::default(),
            })),
        };

        let ctx_p = ctx.clone();
        catalog.add_providers_listener(move |provs| {
            ctx_p.remember_providers(provs);
        });

        let ctx_c = ctx.clone();
        store.connect_connection_changed(move || {
            ctx_c.on_connection();
        });

        let ctx_f = ctx.clone();
        store.connect_playback_failed(move || {
            ctx_f.on_playback_failed();
        });

        if store.connected() {
            ctx.refresh_local_playlists(true, None);
        }
        ctx.refresh_youtube_playlists(false);
        ctx
    }

    // --- アクセサ ---

    pub fn client(&self) -> CliampClient {
        self.inner.borrow().client.clone()
    }

    pub fn store(&self) -> PlayerStore {
        self.inner.borrow().store.clone()
    }

    pub fn catalog(&self) -> Catalog {
        self.inner.borrow().catalog.clone()
    }

    pub fn artwork(&self) -> ArtworkLoader {
        self.inner.borrow().artwork.clone()
    }

    pub fn radio(&self) -> RadioBrowser {
        self.inner.borrow().radio.clone()
    }

    pub fn state(&self) -> Rc<RefCell<GuiState>> {
        Rc::clone(&self.inner.borrow().state)
    }

    pub fn imports(&self) -> Rc<RefCell<ImportIndex>> {
        Rc::clone(&self.inner.borrow().imports)
    }

    pub fn charts(&self) -> TopCharts {
        self.inner.borrow().charts.clone()
    }

    pub fn window(&self) -> Option<adw::ApplicationWindow> {
        self.inner.borrow().hooks.window.clone()
    }

    pub fn set_window_hooks(
        &self,
        window: adw::ApplicationWindow,
        navigate: impl Fn(&str, NavParams) + 'static,
        toast: impl Fn(&str, Option<&str>) -> Option<adw::Toast> + 'static,
        toggle_panel: impl Fn(&str) + 'static,
        show_fullscreen: impl Fn(bool) + 'static,
    ) {
        let mut b = self.inner.borrow_mut();
        b.hooks.window = Some(window);
        b.hooks.navigate = Some(Box::new(navigate));
        b.hooks.toast = Some(Box::new(toast));
        b.hooks.toggle_panel = Some(Box::new(toggle_panel));
        b.hooks.show_fullscreen = Some(Box::new(show_fullscreen));
    }

    pub fn set_secondary_window_hooks(
        &self,
        open_miniplayer: impl Fn() + 'static,
        open_equalizer: impl Fn() + 'static,
    ) {
        let mut b = self.inner.borrow_mut();
        b.hooks.open_miniplayer = Some(Box::new(open_miniplayer));
        b.hooks.open_equalizer = Some(Box::new(open_equalizer));
    }

    // --- シグナル ---

    pub fn connect_local_playlists_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .local_playlists_listeners
            .add(Box::new(f))
    }

    pub fn connect_providers_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().providers_listeners.add(Box::new(f))
    }

    pub fn connect_saved_playlists_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .saved_playlists_listeners
            .add(Box::new(f))
    }

    pub fn connect_account_playlists_changed<F: Fn(&str) + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .account_playlists_listeners
            .add(Box::new(f))
    }

    pub fn emit_local_playlists_changed(&self) {
        let cbs = self.inner.borrow().local_playlists_listeners.snapshot();
        for cb in cbs {
            cb();
        }
    }

    pub fn emit_providers_changed(&self) {
        let cbs = self.inner.borrow().providers_listeners.snapshot();
        for cb in cbs {
            cb();
        }
    }

    pub fn emit_saved_playlists_changed(&self) {
        let cbs = self.inner.borrow().saved_playlists_listeners.snapshot();
        for cb in cbs {
            cb();
        }
    }

    pub fn emit_account_playlists_changed(&self, provider: &str) {
        let cbs = self.inner.borrow().account_playlists_listeners.snapshot();
        for cb in cbs {
            cb(provider);
        }
    }

    pub fn connect_integrations_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .integrations_listeners
            .add(Box::new(f))
    }

    pub fn emit_integrations_changed(&self) {
        let cbs = self.inner.borrow().integrations_listeners.snapshot();
        for cb in cbs {
            cb();
        }
    }

    pub fn connect_youtube_playlists_changed<F: Fn() + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .youtube_playlists_listeners
            .add(Box::new(f))
    }

    pub fn emit_youtube_playlists_changed(&self) {
        let cbs = self.inner.borrow().youtube_playlists_listeners.snapshot();
        for cb in cbs {
            cb();
        }
    }

    // --- 窓操作 ---

    pub fn navigate(&self, page_id: &str, params: NavParams) {
        let ptr: Option<*const dyn Fn(&str, NavParams)> = {
            let b = self.inner.borrow();
            b.hooks
                .navigate
                .as_ref()
                .map(|f| &**f as *const dyn Fn(&str, NavParams))
        };
        if let Some(p) = ptr {
            unsafe { (*p)(page_id, params) };
        }
    }

    pub fn toast(&self, text: &str) -> Option<adw::Toast> {
        self.toast_with_uri(text, None)
    }

    pub fn toast_with_uri(&self, text: &str, action_uri: Option<&str>) -> Option<adw::Toast> {
        let ptr: Option<*const dyn Fn(&str, Option<&str>) -> Option<adw::Toast>> = {
            let b = self.inner.borrow();
            b.hooks
                .toast
                .as_ref()
                .map(|f| &**f as *const dyn Fn(&str, Option<&str>) -> Option<adw::Toast>)
        };
        if let Some(p) = ptr {
            unsafe { (*p)(text, action_uri) }
        } else {
            log(text);
            None
        }
    }

    pub fn toggle_panel(&self, name: &str) {
        let ptr: Option<*const dyn Fn(&str)> = {
            let b = self.inner.borrow();
            b.hooks
                .toggle_panel
                .as_ref()
                .map(|f| &**f as *const dyn Fn(&str))
        };
        if let Some(p) = ptr {
            unsafe { (*p)(name) };
        }
    }

    pub fn show_fullscreen(&self, on: bool) {
        let ptr: Option<*const dyn Fn(bool)> = {
            let b = self.inner.borrow();
            b.hooks
                .show_fullscreen
                .as_ref()
                .map(|f| &**f as *const dyn Fn(bool))
        };
        if let Some(p) = ptr {
            unsafe { (*p)(on) };
        }
    }

    pub fn open_miniplayer(&self) {
        let ptr: Option<*const dyn Fn()> = {
            let b = self.inner.borrow();
            b.hooks
                .open_miniplayer
                .as_ref()
                .map(|f| &**f as *const dyn Fn())
        };
        if let Some(p) = ptr {
            unsafe { (*p)() };
        }
    }

    pub fn open_equalizer(&self) {
        let ptr: Option<*const dyn Fn()> = {
            let b = self.inner.borrow();
            b.hooks
                .open_equalizer
                .as_ref()
                .map(|f| &**f as *const dyn Fn())
        };
        if let Some(p) = ptr {
            unsafe { (*p)() };
        }
    }

    // --- 再生失敗 / Soloist / Spotify 接続 ---

    fn on_playback_failed(&self) {
        let st = self.store().status();
        let Some((short, _)) = st.playback_problem() else {
            return;
        };
        let Some(ref track) = st.track else {
            return;
        };
        let mut title = track.display_title();
        if title.chars().count() > 18 {
            title = format!("{}…", title.chars().take(17).collect::<String>());
        }
        let err = st.playback_error.to_lowercase();
        if track.spotify_id().is_some() && err.contains("soloist") {
            let msg = format!(
                "「{title}」を再生できません — {}",
                playback_error_headline(&short)
            );
            if let Some(toast) = self.toast(&msg) {
                toast.set_button_label(Some("連携設定を開く"));
                let ctx = self.clone();
                toast.connect_button_clicked(move |_| ctx.open_settings("spotify"));
            }
            return;
        }
        if track.spotify_id().is_some()
            && self.store().supports("connect_spotify_playback")
            && (err.contains("spotify: streaming unavailable") || err.contains("sign-in required"))
        {
            if let Some(toast) = self.toast(
                "Spotify の曲を再生するには、Premium アカウントで再生用の接続を許可してください",
            ) {
                toast.set_button_label(Some("連携設定を開く"));
                let ctx = self.clone();
                toast.connect_button_clicked(move |_| ctx.open_settings("spotify"));
            }
            return;
        }
        self.toast(&format!(
            "「{title}」を再生できません — {}",
            playback_error_headline(&short)
        ));
    }

    pub fn open_settings(&self, focus_service: &str) {
        self.navigate(
            "settings",
            NavParams {
                provider: focus_service.to_string(),
                ..Default::default()
            },
        );
    }

    pub fn open_soloist_setup(&self) {
        self.open_settings("spotify");
    }

    pub fn connect_spotify_playback(&self) {
        let pb = self
            .inner
            .borrow()
            .provider_playback
            .get("spotify")
            .cloned()
            .unwrap_or_default();
        if pb == "soloist" || pb == "soloist-setup" {
            self.open_soloist_setup();
            return;
        }
        if self.inner.borrow().spotify_playback_connecting {
            self.toast("ブラウザーで Spotify の接続を完了してください");
            return;
        }
        if !self.store().supports("connect_spotify_playback") {
            self.toast(UNSUPPORTED_TEXT);
            return;
        }
        self.inner.borrow_mut().spotify_playback_connecting = true;
        self.toast("ブラウザーで Spotify Premium アカウントの接続を許可してください");
        let ctx = self.clone();
        self.client().request(
            "connect_spotify_playback",
            Map::new(),
            None,
            None,
            Some(Box::new(move |resp: Response| {
                ctx.inner.borrow_mut().spotify_playback_connecting = false;
                if !resp.ok {
                    if resp.error.contains("access_denied") {
                        ctx.toast("Spotify の接続がキャンセルされました。プレイリスト画面から再試行できます");
                    } else if resp.error.contains("streaming unavailable") {
                        ctx.toast("Spotify が再生を許可しませんでした。Premium アカウントで接続してください");
                    } else {
                        ctx.toast(&format!("Spotify の再生に接続できませんでした。{}", resp.message()));
                    }
                    return;
                }
                ctx.catalog().session_changed("spotify");
                ctx.emit_account_playlists_changed("spotify");
                ctx.toast("Spotify の再生に接続しました。再生したい曲を選んでください");
            })),
        );
    }

    // --- 再生 ---

    pub fn play_tracks(&self, tracks: &[Track], index: usize, source: Option<Source>) {
        if tracks.is_empty() {
            return;
        }
        if !self.store().supports("replace") {
            self.toast(UNSUPPORTED_TEXT);
            return;
        }
        let idx = index.min(tracks.len() - 1);
        let ctx = self.clone();
        self.store().replace(
            tracks,
            idx,
            source,
            Some(Box::new(move |resp| {
                if !resp.ok {
                    ctx.toast(&format!("再生できませんでした: {}", resp.message()));
                }
            })),
        );
    }

    pub fn play_now(&self, track: &Track) {
        if !self.store().supports("enqueue") {
            self.toast(UNSUPPORTED_TEXT);
            return;
        }
        let ctx = self.clone();
        self.store().enqueue(
            &[track.clone()],
            "now",
            Some(Box::new(move |resp| {
                if !resp.ok {
                    ctx.toast(&format!("再生できませんでした: {}", resp.message()));
                }
            })),
        );
    }

    pub fn load_provider(&self, provider: &str, id: &str, index: usize, name: &str) {
        if !self.store().supports("load_provider") {
            self.toast(UNSUPPORTED_TEXT);
            return;
        }
        let ctx = self.clone();
        self.catalog().load(
            provider,
            id,
            index,
            name,
            Some(Box::new(move |resp| {
                if !resp.ok {
                    ctx.toast(&format!("読み込めませんでした: {}", resp.message()));
                }
            })),
        );
    }

    pub fn start_station(&self, track: &Track) {
        let Some(vid) = track.youtube_id() else {
            self.toast("この曲からはステーションを作れません");
            return;
        };
        let label = if !track.artist.is_empty() {
            track.artist.clone()
        } else {
            track.display_title()
        };
        let name = format!("{label} のステーション");
        self.toast(&format!("「{name}」を読み込んでいます…"));
        self.load_provider("url", &mix_url(&vid), 0, &name);
    }

    // --- プロバイダー ---

    pub fn remember_providers(&self, providers: &[ProviderInfo]) {
        let changed = {
            let mut b = self.inner.borrow_mut();
            let before: HashMap<String, String> = b
                .provider_playback
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut new_pb = HashMap::new();
            for info in providers {
                if !info.name.is_empty() {
                    b.provider_names.insert(info.key.clone(), info.name.clone());
                }
                new_pb.insert(info.key.clone(), info.playback.clone());
            }
            let after: HashMap<String, String> = new_pb
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            b.provider_playback = new_pb;
            before != after
        };
        if changed {
            self.emit_providers_changed();
        }
    }

    pub fn provider_label(&self, key: &str) -> String {
        if let Some(name) = self.inner.borrow().provider_names.get(key) {
            return name.clone();
        }
        match key {
            "local" => "この PC".to_string(),
            "spotify" => "Spotify".to_string(),
            "youtube" | "ytmusic" | "url" => "YouTube".to_string(),
            "youtube-account" => "YouTube Music".to_string(),
            "radio" => "ラジオ".to_string(),
            _ => key.to_string(),
        }
    }

    pub fn provider_playback(&self, key: &str) -> String {
        self.inner
            .borrow()
            .provider_playback
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    // --- ローカルプレイリスト ---

    pub fn local_playlists(&self) -> Vec<String> {
        self.inner.borrow().local_playlists.clone()
    }

    pub fn refresh_local_playlists(
        &self,
        force: bool,
        then: Option<Box<dyn FnOnce(Option<Vec<String>>) + 'static>>,
    ) {
        if !self.store().supports("playlists") {
            let changed = {
                let mut b = self.inner.borrow_mut();
                b.local_playlists_loaded = false;
                let was_non_empty = !b.local_playlists.is_empty();
                b.local_playlists.clear();
                was_non_empty
            };
            if changed {
                self.emit_local_playlists_changed();
            }
            if let Some(cb) = then {
                cb(None);
            }
            return;
        }
        let ctx = self.clone();
        self.catalog().playlists("local", force, move |res| {
            let Ok(list) = res else {
                if let Some(cb) = then {
                    cb(None);
                }
                return;
            };
            let names: Vec<String> = list
                .into_iter()
                .filter(|info| info.id != RECENTLY_PLAYED)
                .map(|info| info.name)
                .collect();
            let changed = {
                let mut b = ctx.inner.borrow_mut();
                b.local_playlists_loaded = true;
                b.imports.borrow_mut().prune(&names);
                if names != b.local_playlists {
                    b.local_playlists = names.clone();
                    true
                } else {
                    false
                }
            };
            if changed {
                ctx.emit_local_playlists_changed();
            }
            if let Some(cb) = then {
                cb(Some(names));
            }
        });
    }

    fn on_connection(&self) {
        self.inner.borrow_mut().local_playlists_loaded = false;
        if self.store().connected() {
            self.catalog().invalidate(None);
            self.refresh_local_playlists(true, None);
        }
        self.refresh_youtube_playlists(false);
    }

    pub fn youtube_playlists(&self) -> Vec<PlaylistInfo> {
        self.inner.borrow().youtube_playlists.clone()
    }

    pub fn refresh_youtube_playlists(&self, force: bool) {
        if !youtube_account::is_connected() {
            let changed = {
                let mut b = self.inner.borrow_mut();
                b.youtube_playlists_token += 1;
                let was_non_empty = !b.youtube_playlists.is_empty();
                b.youtube_playlists.clear();
                was_non_empty
            };
            if changed {
                self.emit_youtube_playlists_changed();
            }
            return;
        }
        let tok = {
            let mut b = self.inner.borrow_mut();
            if !force && !b.youtube_playlists.is_empty() {
                return;
            }
            b.youtube_playlists_token += 1;
            b.youtube_playlists_token
        };
        let weak = Rc::downgrade(&self.inner);
        struct SendWeak(std::rc::Weak<RefCell<ContextInner>>);
        unsafe impl Send for SendWeak {}
        let holder = SendWeak(weak);
        let _ = thread::Builder::new()
            .name("yt-account-pls".to_string())
            .spawn(move || {
                let res = youtube_account::list_playlists_info();
                glib::idle_add_once(move || {
                    let h = holder;
                    let Some(rc) = h.0.upgrade() else { return };
                    let ctx = AppContext { inner: rc };
                    match res {
                        Ok(list) => {
                            let changed = {
                                let mut b = ctx.inner.borrow_mut();
                                if b.youtube_playlists_token != tok || !youtube_account::is_connected() {
                                    return;
                                }
                                let diff = b.youtube_playlists != list;
                                b.youtube_playlists = list;
                                diff
                            };
                            if changed {
                                ctx.emit_youtube_playlists_changed();
                            }
                        }
                        Err(e) => {
                            log(&format!("YouTube Music プレイリスト取得失敗: {}", e.message));
                        }
                    }
                });
            });
    }

    pub fn saved_playlists(&self) -> Vec<PlaylistInfo> {
        self.state().borrow().saved_playlists()
    }

    pub fn is_playlist_saved(&self, provider: &str, id: &str) -> bool {
        self.state().borrow().is_playlist_saved(provider, id)
    }

    pub fn set_playlist_saved(&self, hit: PlaylistInfo, saved: bool) -> bool {
        let before = self.is_playlist_saved(&hit.provider, &hit.id);
        let ok = self.state().borrow_mut().set_playlist_saved(hit, saved);
        if !ok {
            self.toast(if saved {
                "プレイリストを保存できませんでした"
            } else {
                "プレイリストの保存を解除できませんでした"
            });
            return false;
        }
        if before != saved {
            self.emit_saved_playlists_changed();
        }
        true
    }

    pub fn choose_playlist(&self, tracks: Vec<Track>) {
        crate::playlist_picker::present_picker(self, tracks);
    }

    pub fn add_to_playlist(&self, name: &str, tracks: &[Track]) {
        if tracks.is_empty() {
            return;
        }
        if self.imports().borrow_mut().auto_sync_names().iter().any(|n| n == name) {
            self.toast("自動同期中のプレイリストです。手動で追加するには自動同期をオフにしてください。");
            return;
        }
        let ctx = self.clone();
        let name_owned = name.to_string();
        self.catalog().playlist_add(
            name,
            tracks,
            Some(Box::new(move |resp: Response| {
                if resp.ok {
                    let added = resp.get("added").and_then(Value::as_i64);
                    let skipped = resp.get("skipped").and_then(Value::as_i64).unwrap_or(0);
                    match added {
                        None => {
                            ctx.toast(&format!("「{name_owned}」に追加しました"));
                        }
                        Some(0) if skipped > 0 => {
                            ctx.toast(&format!("選んだ曲はすでに「{name_owned}」に入っています"));
                        }
                        Some(n) => {
                            let suffix = if skipped > 0 {
                                format!("（登録済み {skipped} 曲）")
                            } else {
                                String::new()
                            };
                            ctx.toast(&format!("「{name_owned}」に {n} 曲追加しました{suffix}"));
                        }
                    }
                    if ctx.local_playlists().contains(&name_owned) && added != Some(0) {
                        ctx.emit_local_playlists_changed();
                    }
                    ctx.refresh_local_playlists(true, None);
                } else {
                    ctx.toast(&format!(
                        "プレイリストに追加できませんでした: {}",
                        resp.message()
                    ));
                }
            })),
        );
    }

    pub fn ask_new_playlist(&self, tracks: Vec<Track>) {
        let dialog = adw::AlertDialog::builder()
            .heading("新規プレイリスト")
            .body("プレイリストの名前を入力してください。")
            .build();
        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some("名前"));
        entry.set_activates_default(true);
        dialog.set_extra_child(Some(&entry));
        dialog.add_response("cancel", "キャンセル");
        dialog.add_response("create", "作成");
        dialog.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("create"));
        dialog.set_close_response("cancel");
        dialog.set_response_enabled("create", false);

        let dlg_c = dialog.clone();
        entry.connect_changed(move |e| {
            dlg_c.set_response_enabled("create", valid_playlist_name(&e.text()));
        });
        let ctx = self.clone();
        let entry_c = entry.clone();
        dialog.connect_response(None, move |_, resp| {
            let name = entry_c.text().trim().to_string();
            if resp == "create" && valid_playlist_name(&name) {
                ctx.add_to_playlist(&name, &tracks);
            }
        });
        dialog.present(self.window().as_ref());
    }

    // --- Spotify インポート / 同期 ---

    pub fn open_spotify_import(&self, initial_url: &str) {
        crate::importer::open_dialog(self, initial_url);
    }

    pub fn update_spotify_import(&self, name: &str) {
        crate::importer::update_import(self, name);
    }

    pub fn import_record(&self, name: &str) -> Option<ImportRecord> {
        self.imports().borrow_mut().get(name)
    }

    pub fn imported_record(&self, name: &str, tracks: &[Track]) -> Option<ImportRecord> {
        self.imports().borrow_mut().confirm(name, tracks)
    }

    pub fn forget_import(&self, name: &str) {
        self.imports().borrow_mut().forget(name);
    }

    pub fn is_import_busy(&self, name: &str) -> bool {
        self.inner.borrow().spotify_imports_busy.contains(name)
    }

    pub fn set_import_busy(&self, name: &str, busy: bool) {
        let mut b = self.inner.borrow_mut();
        if busy {
            b.spotify_imports_busy.insert(name.to_string());
        } else {
            b.spotify_imports_busy.remove(name);
        }
    }

    pub fn set_auto_sync(&self, name: &str, enabled: bool) -> bool {
        self.imports().borrow_mut().set_auto_sync(name, enabled, true)
    }

    pub fn auto_sync_enabled(&self, name: &str) -> bool {
        self.import_record(name).map(|r| r.auto_sync).unwrap_or(false)
    }

    pub fn set_auto_sync_all(&self, enabled: bool) -> usize {
        self.imports().borrow_mut().set_auto_sync_all(enabled)
    }

    pub fn import_count(&self) -> usize {
        self.imports().borrow_mut().names().len()
    }

    pub fn auto_sync_count(&self) -> usize {
        self.imports().borrow_mut().auto_sync_names().len()
    }

    pub fn sync_all_now(
        &self,
        callback: Option<Box<dyn FnOnce(usize, usize) + 'static>>,
    ) -> (usize, usize) {
        crate::importer::sync_all(self, callback)
    }

    pub fn trigger_sync_all_with_toast(&self) {
        if !self.store().connected() {
            self.toast("cliamp に接続されていません");
            return;
        }
        let ctx_done = self.clone();
        let (due_count, total) = self.sync_all_now(Some(Box::new(move |updated, checked| {
            if checked == 0 {
                return;
            }
            if updated > 0 {
                ctx_done.toast(&format!(
                    "Spotify との同期が完了しました ({updated}/{checked} 件を更新)"
                ));
            } else {
                ctx_done.toast(&format!(
                    "Spotify と同期しました (すべて最新 · {checked} 件)"
                ));
            }
        })));
        if due_count > 0 {
            self.toast(&format!("Spotify とプレイリストを同期しています… ({due_count} 件)"));
        } else if total == 0 {
            self.toast("Spotify のプレイリスト一覧を更新しました");
        } else {
            self.toast("現在プレイリストを同期中です");
        }
    }

    pub fn start_sync(&self) {
        self.charts().start_fetch();
        crate::importer::start_auto_sync(self);
        self.refresh_youtube_playlists(false);
    }

    pub fn stop_sync(&self) {
        self.charts().stop();
        if let Some(id) = self.inner.borrow_mut().sync_timer.take() {
            id.remove();
        }
    }

    pub fn set_sync_timer(&self, id: Option<glib::SourceId>) {
        let mut b = self.inner.borrow_mut();
        if let Some(old) = b.sync_timer.take() {
            old.remove();
        }
        b.sync_timer = id;
    }

    // --- クリップボード / URI ---

    pub fn copy_text(&self, text: &str, done_text: Option<&str>) {
        let clip = self
            .window()
            .map(|w| w.clipboard())
            .or_else(|| gdk::Display::default().map(|d| d.clipboard()));
        let Some(clip) = clip else {
            self.toast("クリップボードを使えません");
            return;
        };
        clip.set_text(text);
        if let Some(msg) = done_text {
            self.toast(msg);
        }
    }

    pub fn open_uri(&self, uri: &str) {
        let launcher = gtk::UriLauncher::new(uri);
        let ctx = self.clone();
        launcher.launch(self.window().as_ref(), None::<&gio::Cancellable>, move |res| {
            if let Err(e) = res {
                ctx.toast(&format!("開けませんでした: {e}"));
            }
        });
    }

    pub fn save_playlist_to_account(&self, info: PlaylistInfo) {
        let Some(key) = public_playlist_key(&info.provider, &info.id) else {
            self.toast("このプレイリストは保存できません。");
            return;
        };
        if key.0 == "spotify" && (key.1.len() != 22 || !key.1.bytes().all(|b| b.is_ascii_alphanumeric())) {
            self.toast("このプレイリストは保存できません。");
            return;
        }
        if self.inner.borrow().pending_account_saves.contains(&key) {
            self.toast("すでに保存処理中です。");
            return;
        }
        if !self.set_playlist_saved(info.clone(), true) {
            return;
        }
        self.inner.borrow_mut().pending_account_saves.insert(key.clone());
        let spotify = key.0 == "spotify";
        let svc_name = if spotify { "Spotify" } else { "YouTube Music" };
        let website_url = if spotify {
            format!("https://open.spotify.com/playlist/{}", key.1)
        } else {
            format!("https://music.youtube.com/playlist?list={}", key.1)
        };

        let ctx = self.clone();
        let key_c = key.clone();
        let info_name = info.name.clone();
        let finish = Rc::new(move |err: Option<String>| {
            ctx.inner.borrow_mut().pending_account_saves.remove(&key_c);
            if let Some(e) = err {
                if let Some(toast) = ctx.toast_with_uri(
                    &format!("「{info_name}」の {svc_name} への保存を確認できませんでした。{e}"),
                    Some(&website_url),
                ) {
                    toast.set_button_label(Some(&format!("{svc_name} で開く")));
                    let ctx_o = ctx.clone();
                    let u = website_url.clone();
                    toast.connect_button_clicked(move |_| ctx_o.open_uri(&u));
                }
            } else {
                ctx.catalog()
                    .invalidate(Some(if spotify { "spotify" } else { "ytmusic" }));
                ctx.emit_account_playlists_changed(if spotify {
                    "spotify"
                } else {
                    "youtube-account"
                });
                if !spotify {
                    ctx.refresh_youtube_playlists(true);
                }
                ctx.toast(&format!("「{info_name}」を {svc_name} のライブラリに保存しました"));
            }
        });

        if spotify {
            if !self.store().supports("save_playlist_to_library") {
                finish(Some("ミュージックの接続を確認してください。".to_string()));
                return;
            }
            let mut fields = Map::new();
            fields.insert("provider".into(), Value::String("spotify".into()));
            fields.insert("id".into(), Value::String(key.1.clone()));
            let fin = Rc::clone(&finish);
            self.client().request(
                "save_playlist_to_library",
                fields,
                None,
                None,
                Some(Box::new(move |resp: Response| {
                    fin(if resp.ok { None } else { Some(resp.message()) });
                })),
            );
        } else {
            if !youtube_account::is_connected() {
                self.inner.borrow_mut().pending_account_saves.remove(&key);
                if let Some(toast) = self.toast(
                    "YouTube Music に保存するには Google アカウントの連携が必要です",
                ) {
                    toast.set_button_label(Some("連携設定を開く"));
                    let ctx_o = self.clone();
                    toast.connect_button_clicked(move |_| ctx_o.open_settings("ytmusic"));
                }
                return;
            }
            let pid = key.1.clone();
            struct SendFin(Option<Rc<dyn Fn(Option<String>)>>);
            unsafe impl Send for SendFin {}
            let fin_wrap = SendFin(Some(finish));
            let _ = thread::Builder::new()
                .name("yt-save-pl".to_string())
                .spawn(move || {
                    let res = youtube_account::save_playlist_to_library(&pid);
                    glib::idle_add_once(move || {
                        let mut w = fin_wrap;
                        if let Some(f) = w.0.take() {
                            f(res.err().map(|e| e.message));
                        }
                    });
                });
        }
    }

    // --- 曲の「…」メニュー ---

    pub fn track_menu(
        &self,
        track: Track,
        index: Option<usize>,
        context: &str,
    ) -> (gio::Menu, gio::SimpleActionGroup) {
        let menu = gio::Menu::new();
        let group = gio::SimpleActionGroup::new();
        let store = self.store();

        let add_act = |name: &str, enabled: bool, handler: Box<dyn Fn(Option<&glib::Variant>)>| {
            let act = gio::SimpleAction::new(name, None);
            act.set_enabled(enabled);
            act.connect_activate(move |_, v| handler(v));
            group.add_action(&act);
        };

        let title = title_of(&track);

        let play = gio::Menu::new();
        play.append(Some("次に再生"), Some("track.play-next"));
        play.append(Some("最後に再生"), Some("track.play-last"));
        menu.append_section(None, &play);
        {
            let ctx = self.clone();
            let t = track.clone();
            let ti = title.clone();
            add_act(
                "play-next",
                store.supports("enqueue"),
                Box::new(move |_| {
                    let c = ctx.clone();
                    let ti2 = ti.clone();
                    ctx.store().enqueue(
                        &[t.clone()],
                        "next",
                        Some(Box::new(move |r| {
                            c.toast(&if r.ok {
                                format!("「{ti2}」を次に再生します")
                            } else {
                                format!("追加できませんでした: {}", r.message())
                            });
                        })),
                    );
                }),
            );
        }
        {
            let ctx = self.clone();
            let t = track.clone();
            let ti = title.clone();
            add_act(
                "play-last",
                store.supports("enqueue"),
                Box::new(move |_| {
                    let c = ctx.clone();
                    let ti2 = ti.clone();
                    ctx.store().enqueue(
                        &[t.clone()],
                        "end",
                        Some(Box::new(move |r| {
                            c.toast(&if r.ok {
                                format!("「{ti2}」を最後に再生します")
                            } else {
                                format!("追加できませんでした: {}", r.message())
                            });
                        })),
                    );
                }),
            );
        }

        if !track.path.is_empty() && !track.live && !track.unplayable {
            let section = gio::Menu::new();
            section.append(Some("この曲をプレイリストに追加…"), Some("track.choose-playlist"));
            let can_save = store.connected() && store.supports("playlist_add");
            {
                let ctx = self.clone();
                let t = track.clone();
                add_act(
                    "choose-playlist",
                    can_save,
                    Box::new(move |_| ctx.choose_playlist(vec![t.clone()])),
                );
            }
            if can_resolve_album(&track) {
                section.append(
                    Some("アルバムをプレイリストに追加…"),
                    Some("track.choose-album"),
                );
                let ctx = self.clone();
                let t = track.clone();
                add_act(
                    "choose-album",
                    can_save,
                    Box::new(move |_| ctx.choose_album_for(&t)),
                );
            }
            menu.append_section(None, &section);
        }

        if !track.live {
            let playlists = gio::Menu::new();
            let names_sec = gio::Menu::new();
            for name in self.local_playlists() {
                let item = gio::MenuItem::new(Some(&menu_label(&name)), None);
                item.set_action_and_target_value(
                    Some("track.add-to-playlist"),
                    Some(&name.to_variant()),
                );
                names_sec.append_item(&item);
            }
            if names_sec.n_items() > 0 {
                playlists.append_section(None, &names_sec);
            }
            let extra = gio::Menu::new();
            extra.append(Some("新規プレイリスト…"), Some("track.new-playlist"));
            playlists.append_section(None, &extra);

            let add = gio::Menu::new();
            add.append_submenu(Some("このPCのプレイリストに追加"), &playlists);
            menu.append_section(None, &add);

            let can_add = store.supports("playlist_add");
            let act_add = gio::SimpleAction::new("add-to-playlist", Some(glib::VariantTy::STRING));
            act_add.set_enabled(can_add);
            {
                let ctx = self.clone();
                let t = track.clone();
                act_add.connect_activate(move |_, v| {
                    if let Some(name) = v.and_then(|val| val.get::<String>()) {
                        ctx.add_to_playlist(&name, &[t.clone()]);
                    }
                });
            }
            group.add_action(&act_add);

            {
                let ctx = self.clone();
                let t = track.clone();
                add_act(
                    "new-playlist",
                    can_add,
                    Box::new(move |_| ctx.ask_new_playlist(vec![t.clone()])),
                );
            }
            if can_add {
                self.refresh_local_playlists(false, None);
            }
        }

        if track.youtube_id().is_some() {
            let station = gio::Menu::new();
            station.append(Some("ステーションを作成"), Some("track.start-station"));
            menu.append_section(None, &station);
            let ctx = self.clone();
            let t = track.clone();
            add_act(
                "start-station",
                store.supports("load_provider"),
                Box::new(move |_| ctx.start_station(&t)),
            );
        }

        if let Some(url) = track.web_url() {
            let links = gio::Menu::new();
            links.append(Some("リンクをコピー"), Some("track.copy-link"));
            let open_label = if url.starts_with("https://open.spotify.com/") {
                "Spotify で開く"
            } else {
                "ブラウザで開く"
            };
            links.append(Some(open_label), Some("track.open-browser"));
            menu.append_section(None, &links);
            {
                let ctx = self.clone();
                let u = url.clone();
                add_act(
                    "copy-link",
                    true,
                    Box::new(move |_| ctx.copy_text(&u, Some("リンクをコピーしました"))),
                );
            }
            {
                let ctx = self.clone();
                let u = url;
                add_act("open-browser", true, Box::new(move |_| ctx.open_uri(&u)));
            }
        }

        if let Some(idx) = index {
            if context == "nowplaying" {
                let sec = gio::Menu::new();
                sec.append(Some("リストから削除"), Some("track.remove"));
                menu.append_section(None, &sec);
                let ctx = self.clone();
                let path = track.path.clone();
                add_act(
                    "remove",
                    store.supports("remove"),
                    Box::new(move |_| {
                        let c = ctx.clone();
                        ctx.store().remove(
                            idx,
                            Some(&path),
                            Some(Box::new(move |r| {
                                if !r.ok {
                                    c.toast(&format!("削除できませんでした: {}", r.message()));
                                }
                            })),
                        );
                    }),
                );
            } else if let Some(pl_name) = context.strip_prefix("local:").filter(|s| !s.is_empty()) {
                let sec = gio::Menu::new();
                sec.append(
                    Some("プレイリストから削除"),
                    Some("track.remove-from-playlist"),
                );
                menu.append_section(None, &sec);
                let ctx = self.clone();
                let pl = pl_name.to_string();
                let t = track.clone();
                add_act(
                    "remove-from-playlist",
                    store.supports("playlist_remove_track"),
                    Box::new(move |_| ctx.remove_from_playlist(&pl, idx, &t)),
                );
            } else if context == "queue" {
                let sec = gio::Menu::new();
                sec.append(Some("待ち行列から外す"), Some("track.dequeue"));
                menu.append_section(None, &sec);
                let ctx = self.clone();
                let path = track.path.clone();
                add_act(
                    "dequeue",
                    store.supports("queue_edit"),
                    Box::new(move |_| {
                        let c = ctx.clone();
                        ctx.store().queue_edit(
                            "remove",
                            Some(idx),
                            None,
                            Some(&path),
                            Some(Box::new(move |r| {
                                if !r.ok {
                                    c.toast(&format!("外せませんでした: {}", r.message()));
                                }
                            })),
                        );
                    }),
                );
            }
        }

        (menu, group)
    }

    pub fn choose_album_for(&self, track: &Track) {
        self.toast("アルバムの曲を読み込んでいます…");
        let track_c = track.clone();
        let weak = Rc::downgrade(&self.inner);
        struct SendWeak(std::rc::Weak<RefCell<ContextInner>>);
        unsafe impl Send for SendWeak {}
        let holder = SendWeak(weak);
        let _ = thread::Builder::new()
            .name("album-resolve".to_string())
            .spawn(move || {
                let res = resolve_album(&track_c);
                glib::idle_add_once(move || {
                    let h = holder;
                    let Some(rc) = h.0.upgrade() else { return };
                    let ctx = AppContext { inner: rc };
                    if !ctx.store().connected() {
                        return;
                    }
                    match res {
                        Ok(tracks) if !tracks.is_empty() => ctx.choose_playlist(tracks),
                        Ok(_) => {
                            ctx.toast("アルバムが見つかりません");
                        }
                        Err(err) => {
                            ctx.toast(&err);
                        }
                    }
                });
            });
    }

    fn remove_from_playlist(&self, name: &str, index: usize, track: &Track) {
        let ctx = self.clone();
        let name_owned = name.to_string();
        let track_owned = track.clone();
        self.catalog().tracks("local", name, true, move |res| {
            let Ok(list) = res else {
                if let Err(e) = res {
                    ctx.toast(&format!("削除できませんでした: {}", e.message()));
                }
                return;
            };
            if list.get(index).map(|t| t.path == track_owned.path).unwrap_or(false) {
                ctx.remove_at(&name_owned, index, &track_owned, false);
                return;
            }
            let cands: Vec<usize> = list
                .iter()
                .enumerate()
                .filter(|(_, t)| t.path == track_owned.path)
                .map(|(i, _)| i)
                .collect();
            if cands.is_empty() {
                ctx.toast(&format!(
                    "「{name_owned}」の中身が変わっていたので、削除しませんでした"
                ));
                ctx.emit_local_playlists_changed();
                return;
            }
            let best = *cands
                .iter()
                .min_by_key(|&&i| i.abs_diff(index))
                .unwrap();
            ctx.remove_at(&name_owned, best, &track_owned, false);
        });
    }

    fn remove_at(&self, name: &str, index: usize, track: &Track, retried: bool) {
        let ctx = self.clone();
        let name_owned = name.to_string();
        let track_owned = track.clone();
        self.catalog().playlist_remove_track(
            name,
            index,
            Some(&track.path),
            Some(Box::new(move |resp: Response| {
                if !resp.ok && resp.error == STALE && !retried {
                    ctx.remove_from_playlist(&name_owned, index, &track_owned);
                    return;
                }
                if !resp.ok {
                    ctx.toast(&format!("削除できませんでした: {}", resp.message()));
                    return;
                }
                let ctx2 = ctx.clone();
                let n2 = name_owned.clone();
                ctx.refresh_local_playlists(
                    true,
                    Some(Box::new(move |names| {
                        if let Some(list) = names {
                            if !list.contains(&n2) {
                                ctx2.toast(&format!("「{n2}」は空になったので削除しました"));
                                return;
                            }
                        }
                        ctx2.toast(&format!("「{n2}」から削除しました"));
                        ctx2.emit_local_playlists_changed();
                    })),
                );
            })),
        );
    }
}
