//! サイドバー (macOS 27 の形: 窓の端まで続く帯、赤い記号、選択は灰色の面と太字)。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::pango;
use serde_json::{Map, Value};

use crate::artwork::ArtSubject;
use crate::context::{AppContext, NavParams};
use crate::protocol::{
    is_spotify_owner_premium_required, public_playlist_key, PlaylistInfo, SPOTIFY_OWNER_PREMIUM,
};
use crate::soloist_setup;
use crate::widgets::{make_label, Artwork};
use crate::youtube_account;

const FIXED_ITEMS: &[(&str, &str, &str, &str)] = &[
    ("search", "検索", "music-search-symbolic", ""),
    ("home", "ホーム", "music-home-symbolic", ""),
    ("radio", "ラジオ", "music-radio-symbolic", ""),
    ("recent", "最近再生した項目", "music-recent-symbolic", "library"),
    ("nowplaying", "再生中のリスト", "music-note-list-symbolic", "library"),
    ("playlists", "すべてのプレイリスト", "music-grid-symbolic", "playlists"),
];

const SKIP_PROVIDERS: &[&str] = &["local", "radio"];
const IMPORT_ACTION: &str = "action:spotify-import";
const IMPORT_LABEL: &str = "Spotify から取り込む…";

fn section_title(sec: &str) -> &'static str {
    match sec {
        "library" => "ライブラリ",
        "playlists" => "プレイリスト",
        _ => "",
    }
}

fn state_text(st: &str) -> &'static str {
    match st {
        "playing" => "再生中",
        "paused" => "一時停止",
        "stopped" => "停止",
        "loading" => "読み込み中",
        _ => "未接続",
    }
}

pub fn page_key(page_id: &str, params: &NavParams) -> String {
    if page_id == "playlist" && !params.provider.is_empty() && !params.id.is_empty() {
        format!("playlist:{}:{}", params.provider, params.id)
    } else {
        page_id.to_string()
    }
}

#[derive(Clone)]
struct RowMeta {
    row: gtk::ListBoxRow,
    page_id: String,
    params: NavParams,
    section: String,
    key: String,
}

struct SidebarInner {
    ctx: AppContext,
    list: gtk::ListBox,
    fixed_rows: Vec<RowMeta>,
    playlist_rows: Vec<RowMeta>,
    selected_key: Option<String>,
    provider_lists: HashMap<String, Vec<PlaylistInfo>>,
    provider_order: Vec<String>,
    provider_names: Vec<String>,
    fetch_token: u64,
    spotify_blocked: bool,
    on_select: Rc<dyn Fn(&str, NavParams)>,
    status_provider_label: gtk::Label,
    settings_btn: gtk::Button,
    sp_dot: gtk::Box,
    yt_dot: gtk::Box,
    dots_token: u64,
}

#[derive(Clone)]
pub struct Sidebar {
    pub widget: adw::ToolbarView,
    inner: Rc<RefCell<SidebarInner>>,
    syncing: Rc<Cell<bool>>,
}

impl Sidebar {
    pub fn new(ctx: AppContext, on_select: impl Fn(&str, NavParams) + 'static) -> Self {
        let view = adw::ToolbarView::new();
        view.add_css_class("music-sidebar");
        view.add_css_class("music-sidebar-view");

        let header = adw::HeaderBar::new();
        header.add_css_class("music-sidebar-header");
        header.set_show_title(false);
        header.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
        view.add_top_bar(&header);

        let list = gtk::ListBox::new();
        list.add_css_class("navigation-sidebar");
        list.add_css_class("music-sidebar-list");
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.add_css_class("music-sidebar-scroller");
        scroller.set_child(Some(&list));
        view.set_content(Some(&scroller));

        let footer = gtk::Box::new(gtk::Orientation::Vertical, 2);
        footer.add_css_class("music-sidebar-footer");
        let (settings_btn, sp_dot, yt_dot) = build_settings_button();
        let (status_btn, status_provider_label) = build_status_button(&ctx);
        footer.append(&settings_btn);
        footer.append(&status_btn);
        view.add_bottom_bar(&footer);

        let mut fixed_rows = Vec::new();
        let mut prev_sec = "";
        for &(pid, title, icon, section) in FIXED_ITEMS {
            let row = build_sidebar_row(title, Some(icon), None, None, None, false);
            if !section.is_empty() && section != prev_sec {
                let hdr = gtk::Label::new(Some(section_title(section)));
                hdr.set_xalign(0.0);
                hdr.set_ellipsize(pango::EllipsizeMode::End);
                hdr.add_css_class("music-sidebar-section");
                row.set_header(Some(&hdr));
            }
            prev_sec = section;
            list.append(&row);
            fixed_rows.push(RowMeta {
                row,
                page_id: pid.to_string(),
                params: NavParams::default(),
                section: section.to_string(),
                key: pid.to_string(),
            });
        }

        let inner = Rc::new(RefCell::new(SidebarInner {
            ctx: ctx.clone(),
            list: list.clone(),
            fixed_rows,
            playlist_rows: Vec::new(),
            selected_key: None,
            provider_lists: HashMap::new(),
            provider_order: Vec::new(),
            provider_names: Vec::new(),
            fetch_token: 0,
            spotify_blocked: false,
            on_select: Rc::new(on_select),
            status_provider_label,
            settings_btn: settings_btn.clone(),
            sp_dot,
            yt_dot,
            dots_token: 0,
        }));

        let sb = Self {
            widget: view.clone(),
            inner: Rc::clone(&inner),
            syncing: Rc::new(Cell::new(false)),
        };

        // 選択・クリック処理
        {
            let sb_c = sb.clone();
            list.connect_row_activated(move |_, row| {
                sb_c.on_row_activated(row);
            });
        }
        {
            let sb_c = sb.clone();
            settings_btn.connect_clicked(move |_| {
                let on_select = Rc::clone(&sb_c.inner.borrow().on_select);
                on_select("settings", NavParams::default());
            });
        }

        // 右クリックメニュー (Spotify 取り込み / 更新 / 一括自動同期)
        {
            let menu_actions = gio::SimpleActionGroup::new();
            let imp_act = gio::SimpleAction::new("import-spotify", None);
            {
                let ctx_c = ctx.clone();
                imp_act.connect_activate(move |_, _| ctx_c.open_spotify_import(""));
            }
            menu_actions.add_action(&imp_act);

            let upd_act = gio::SimpleAction::new("update-spotify", Some(glib::VariantTy::STRING));
            {
                let ctx_c = ctx.clone();
                upd_act.connect_activate(move |_, param| {
                    if let Some(name) = param.and_then(|v| v.get::<String>()) {
                        ctx_c.update_spotify_import(&name);
                    }
                });
            }
            menu_actions.add_action(&upd_act);

            let sync_now = gio::SimpleAction::new("sync-now", None);
            {
                let ctx_c = ctx.clone();
                sync_now.connect_activate(move |_, _| {
                    ctx_c.trigger_sync_all_with_toast();
                });
            }
            menu_actions.add_action(&sync_now);

            let sync_all = gio::SimpleAction::new_stateful("auto-sync-all", None, &false.to_variant());
            {
                let ctx_c = ctx.clone();
                sync_all.connect_change_state(move |act, val| {
                    if let Some(en) = val.and_then(|v| v.get::<bool>()) {
                        let changed = ctx_c.set_auto_sync_all(en);
                        act.set_state(&en.to_variant());
                        let msg = if changed > 0 {
                            if en {
                                "すべてのプレイリストを自動で同期します"
                            } else {
                                "すべてのプレイリストを自動では同期しません"
                            }
                        } else {
                            "変更はありません"
                        };
                        ctx_c.toast(msg);
                    }
                });
            }
            menu_actions.add_action(&sync_all);
            view.insert_action_group("sidebar", Some(&menu_actions));

            let sec_click = gtk::GestureClick::new();
            sec_click.set_button(gdk::BUTTON_SECONDARY);
            let sb_c = sb.clone();
            let ma_c = menu_actions.clone();
            sec_click.connect_pressed(move |g, _, x, y| {
                if sb_c.popup_context_menu(&ma_c, x, y) {
                    g.set_state(gtk::EventSequenceState::Claimed);
                }
            });
            list.add_controller(sec_click);
        }

        // イベント購読
        {
            let sb_c = sb.clone();
            ctx.connect_local_playlists_changed(move || sb_c.rebuild_playlists());
        }
        {
            let sb_c = sb.clone();
            ctx.connect_saved_playlists_changed(move || sb_c.rebuild_playlists());
        }
        {
            let sb_c = sb.clone();
            ctx.connect_account_playlists_changed(move |_| sb_c.refresh());
        }
        {
            let sb_c = sb.clone();
            ctx.connect_youtube_playlists_changed(move || sb_c.rebuild_playlists());
        }
        {
            let sb_c = sb.clone();
            ctx.connect_integrations_changed(move || sb_c.refresh_integration_dots());
        }
        {
            let sb_c = sb.clone();
            ctx.store().connect_connection_changed(move || {
                sb_c.refresh_integration_dots();
                if sb_c.inner.borrow().ctx.store().connected() {
                    sb_c.refresh();
                } else {
                    {
                        let mut b = sb_c.inner.borrow_mut();
                        b.provider_lists.clear();
                        b.provider_order.clear();
                        b.spotify_blocked = false;
                    }
                    sb_c.rebuild_playlists();
                }
            });
        }

        sb.rebuild_playlists();
        sb.refresh_integration_dots();
        if ctx.store().connected() {
            sb.refresh();
        }
        sb
    }

    pub fn select_key(&self, key: Option<&str>) {
        let is_settings = key == Some("settings");
        let (list, settings_btn, found) = {
            let mut b = self.inner.borrow_mut();
            b.selected_key = key.map(String::from);
            let found = if is_settings {
                None
            } else {
                key.and_then(|k| {
                    b.fixed_rows
                        .iter()
                        .chain(b.playlist_rows.iter())
                        .find(|m| m.key == k)
                        .map(|m| m.row.clone())
                })
            };
            (b.list.clone(), b.settings_btn.clone(), found)
        };
        self.syncing.set(true);
        if is_settings {
            settings_btn.add_css_class("selected");
            list.unselect_all();
        } else {
            settings_btn.remove_css_class("selected");
            match found {
                Some(row) => list.select_row(Some(&row)),
                None => list.unselect_all(),
            }
        }
        self.syncing.set(false);
    }

    pub fn refresh_integration_dots(&self) {
        let apply_dots = |sp_dot: &gtk::Box,
                          yt_dot: &gtk::Box,
                          settings_btn: &gtk::Button,
                          sp_state: &str,
                          yt_state: &str,
                          sp_tip: &str,
                          yt_tip: &str| {
            for cls in ["ok", "warn", "off"] {
                if cls == sp_state {
                    sp_dot.add_css_class(cls);
                } else {
                    sp_dot.remove_css_class(cls);
                }
                if cls == yt_state {
                    yt_dot.add_css_class(cls);
                } else {
                    yt_dot.remove_css_class(cls);
                }
            }
            settings_btn.set_tooltip_text(Some(&format!(
                "サービス連携・設定（Spotify: {sp_tip} / YouTube Music: {yt_tip}）"
            )));
        };

        let sol = soloist_setup::status();
        let yt_conn = youtube_account::is_connected();
        let (ctx, sp_dot, yt_dot, settings_btn, tok) = {
            let mut b = self.inner.borrow_mut();
            b.dots_token += 1;
            (
                b.ctx.clone(),
                b.sp_dot.clone(),
                b.yt_dot.clone(),
                b.settings_btn.clone(),
                b.dots_token,
            )
        };

        let init_sp = if sol.paired {
            "warn"
        } else if sol.has_api_key {
            "warn"
        } else {
            "off"
        };
        let init_yt = if yt_conn { "ok" } else { "off" };
        apply_dots(
            &sp_dot,
            &yt_dot,
            &settings_btn,
            init_sp,
            init_yt,
            if sol.paired { "再生接続済み" } else { "未確認" },
            if yt_conn { "連携済み" } else { "標準モード" },
        );

        if !ctx.store().connected() || !ctx.store().supports("integrations_status") {
            return;
        }
        let sb = self.clone();
        ctx.client().request(
            "integrations_status",
            Map::new(),
            None,
            None,
            Some(Box::new(move |resp| {
                if sb.inner.borrow().dots_token != tok || !resp.ok {
                    return;
                }
                let sp_obj = resp.data.get("spotify").and_then(Value::as_object);
                let sol_obj = resp.data.get("soloist").and_then(Value::as_object);
                let yt_obj = resp.data.get("ytmusic").and_then(Value::as_object);

                let sp_conn = sp_obj
                    .and_then(|o| o.get("connected"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let sol_en = sol_obj
                    .and_then(|o| o.get("enabled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let sol_paired = sol_obj
                    .and_then(|o| o.get("paired"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let sol_key = sol_obj
                    .and_then(|o| o.get("has_api_key"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let cookies = yt_obj
                    .and_then(|o| o.get("cookies_from"))
                    .and_then(Value::as_str)
                    .unwrap_or("");

                let (sp_state, sp_tip) = if sp_conn && (!sol_en || sol_paired) {
                    ("ok", "連携済み")
                } else if sp_conn || sol_paired || sol_key {
                    ("warn", "一部設定済み")
                } else {
                    ("off", "未連携")
                };

                let yt_acc_conn = youtube_account::is_connected();
                let (yt_state, yt_tip) = if yt_acc_conn {
                    ("ok", "Google 連携済み")
                } else if !cookies.trim().is_empty() {
                    ("warn", "Cookie 設定済み")
                } else {
                    ("off", "標準モード")
                };

                let b = sb.inner.borrow();
                apply_dots(
                    &b.sp_dot,
                    &b.yt_dot,
                    &b.settings_btn,
                    sp_state,
                    yt_state,
                    sp_tip,
                    yt_tip,
                );
            })),
        );
    }

    fn on_row_activated(&self, row: &gtk::ListBoxRow) {
        if self.syncing.get() {
            return;
        }
        let meta = {
            let b = self.inner.borrow();
            b.fixed_rows
                .iter()
                .chain(b.playlist_rows.iter())
                .find(|m| m.row == *row)
                .cloned()
        };
        let Some(m) = meta else { return };
        if m.page_id == IMPORT_ACTION {
            let (cur, ctx) = {
                let b = self.inner.borrow();
                (b.selected_key.clone(), b.ctx.clone())
            };
            self.select_key(cur.as_deref());
            ctx.open_spotify_import("");
            return;
        }
        let on_select = {
            let mut b = self.inner.borrow_mut();
            b.selected_key = Some(m.key.clone());
            Rc::clone(&b.on_select)
        };
        on_select(&m.page_id, m.params);
    }

    fn popup_context_menu(&self, actions: &gio::SimpleActionGroup, x: f64, y: f64) -> bool {
        let b = self.inner.borrow();
        let row_opt = b.list.row_at_y(y as i32);
        let mut is_header = false;
        let meta = if let Some(r) = row_opt {
            b.fixed_rows
                .iter()
                .chain(b.playlist_rows.iter())
                .find(|m| m.row == r)
                .cloned()
        } else {
            b.fixed_rows
                .iter()
                .chain(b.playlist_rows.iter())
                .find(|m| {
                    m.row
                        .header()
                        .filter(|h| h.is_visible())
                        .and_then(|h| h.compute_bounds(&b.list))
                        .map(|bounds| {
                            let by = bounds.y() as f64;
                            let bh = bounds.height() as f64;
                            y >= by && y < by + bh
                        })
                        .unwrap_or(false)
                })
                .cloned()
                .inspect(|_| is_header = true)
        };
        let Some(m) = meta else { return false };
        if m.section != "playlists" {
            return false;
        }
        let store = b.ctx.store();
        let can_save = store.connected() && store.supports("playlist_add");
        let can_replace = can_save && store.supports("playlist_delete");
        let menu = gio::Menu::new();
        let main = gio::Menu::new();
        main.append(Some(IMPORT_LABEL), Some("sidebar.import-spotify"));
        main.append(Some("Spotify とすべて同期"), Some("sidebar.sync-now"));
        menu.append_section(None, &main);
        if let Some(a) = actions.lookup_action("import-spotify").and_downcast::<gio::SimpleAction>() {
            a.set_enabled(can_save);
        }
        if let Some(a) = actions.lookup_action("sync-now").and_downcast::<gio::SimpleAction>() {
            a.set_enabled(store.connected());
        }

        let sync_sec = gio::Menu::new();
        sync_sec.append(Some("すべてのプレイリストを自動同期"), Some("sidebar.auto-sync-all"));
        menu.append_section(None, &sync_sec);
        if let Some(a) = actions.lookup_action("auto-sync-all").and_downcast::<gio::SimpleAction>() {
            let total = b.ctx.import_count();
            let on_cnt = b.ctx.auto_sync_count();
            a.set_state(&(total > 0 && on_cnt == total).to_variant());
            a.set_enabled(can_replace && total > 0);
        }

        if !is_header && m.params.provider == "local" && !m.params.id.is_empty() {
            if b.ctx.import_record(&m.params.id).is_some() {
                let upd = gio::Menu::new();
                let item = gio::MenuItem::new(Some("Spotify から更新"), None);
                item.set_action_and_target_value(
                    Some("sidebar.update-spotify"),
                    Some(&m.params.id.to_variant()),
                );
                upd.append_item(&item);
                menu.append_section(None, &upd);
                let busy = b.ctx.is_import_busy(&m.params.id);
                if let Some(a) = actions.lookup_action("update-spotify").and_downcast::<gio::SimpleAction>() {
                    a.set_enabled(can_replace && !busy);
                }
            }
        }
        let pop = gtk::PopoverMenu::from_model(Some(&menu));
        pop.add_css_class("music-sidebar-menu");
        pop.set_parent(&b.list);
        pop.set_has_arrow(false);
        pop.set_position(gtk::PositionType::Bottom);
        pop.set_halign(gtk::Align::Start);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        let pop_c = pop.clone();
        pop.connect_closed(move |_| {
            let p = pop_c.clone();
            glib::idle_add_local_once(move || {
                if p.parent().is_some() {
                    p.unparent();
                }
            });
        });
        pop.popup();
        true
    }

    pub fn refresh(&self) {
        let (ctx, token) = {
            let mut b = self.inner.borrow_mut();
            let store = b.ctx.store();
            if !store.connected() || !store.supports("providers") {
                b.provider_lists.clear();
                b.provider_order.clear();
                b.spotify_blocked = false;
                drop(b);
                self.rebuild_playlists();
                return;
            }
            b.fetch_token += 1;
            (b.ctx.clone(), b.fetch_token)
        };

        let sb = self.clone();
        ctx.catalog().providers(false, move |res| {
            if sb.inner.borrow().fetch_token != token {
                return;
            }
            let Ok(providers) = res else {
                sb.inner.borrow_mut().provider_names.clear();
                return;
            };
            let wanted: Vec<_> = providers
                .iter()
                .filter(|p| p.playlists && !SKIP_PROVIDERS.contains(&p.key.as_str()))
                .cloned()
                .collect();
            {
                let mut b = sb.inner.borrow_mut();
                b.provider_names = providers
                    .iter()
                    .filter(|p| !p.virtual_provider)
                    .map(|p| if p.name.is_empty() { p.key.clone() } else { p.name.clone() })
                    .collect();
                b.provider_order = wanted.iter().map(|p| p.key.clone()).collect();
                if !b.provider_order.iter().any(|k| k == "spotify") {
                    b.spotify_blocked = false;
                }
                let order_set: HashSet<String> = b.provider_order.iter().cloned().collect();
                b.provider_lists.retain(|k, _| order_set.contains(k));
                let prov_str = if b.provider_names.is_empty() {
                    "—".to_string()
                } else {
                    b.provider_names.join("、")
                };
                b.status_provider_label.set_text(&prov_str);
            }
            sb.rebuild_playlists();

            for info in wanted {
                let sb2 = sb.clone();
                let key = info.key.clone();
                ctx.catalog().playlists(&info.key, false, move |pres| {
                    if sb2.inner.borrow().fetch_token != token {
                        return;
                    }
                    {
                        let mut b = sb2.inner.borrow_mut();
                        match pres {
                            Ok(list) => {
                                b.provider_lists.insert(key.clone(), list);
                                if key == "spotify" {
                                    b.spotify_blocked = false;
                                }
                            }
                            Err(resp) => {
                                b.provider_lists.remove(&key);
                                if key == "spotify" {
                                    b.spotify_blocked = is_spotify_owner_premium_required(&resp.error);
                                }
                            }
                        }
                    }
                    sb2.rebuild_playlists();
                });
            }
        });
    }

    fn rebuild_playlists(&self) {
        let selected_key = self.inner.borrow().selected_key.clone();
        let wanted: Vec<(String, NavParams, String, String)> = {
            let b = self.inner.borrow();
            let store = b.ctx.store();
            let online = store.connected() && store.supports("playlists");
            let mut out = Vec::new();
            let mut seen: HashSet<(String, String)> = HashSet::new();

            if online {
                for name in b.ctx.local_playlists() {
                    let cover = b
                        .ctx
                        .import_record(&name)
                        .map(|r| r.cover_url)
                        .unwrap_or_default();
                    out.push((
                        name.clone(),
                        NavParams {
                            provider: "local".to_string(),
                            id: name.clone(),
                            name: name.clone(),
                            ..Default::default()
                        },
                        format!("local:{name}"),
                        cover,
                    ));
                }
            }
            for info in b.ctx.saved_playlists() {
                if let Some(k) = public_playlist_key(&info.provider, &info.id) {
                    seen.insert(k);
                }
                let title = if info.name.is_empty() {
                    info.id.clone()
                } else {
                    info.name.clone()
                };
                out.push((
                    title,
                    NavParams {
                        provider: info.provider.clone(),
                        id: info.id.clone(),
                        name: info.name.clone(),
                        playlist_info: Some(info.clone()),
                        ..Default::default()
                    },
                    format!("{}:{}", info.provider, info.id),
                    info.image.clone(),
                ));
            }
            for info in b.ctx.youtube_playlists() {
                let ident = public_playlist_key(
                    "url",
                    &format!("https://music.youtube.com/playlist?list={}", info.id),
                )
                .unwrap_or_else(|| ("url".to_string(), info.id.clone()));
                if !seen.insert(ident) {
                    continue;
                }
                let title = if info.name.is_empty() {
                    info.id.clone()
                } else {
                    info.name.clone()
                };
                out.push((
                    title.clone(),
                    NavParams {
                        provider: "youtube-account".to_string(),
                        id: info.id.clone(),
                        name: title,
                        playlist_info: Some(info.clone()),
                        ..Default::default()
                    },
                    format!("youtube-account:{}", info.id),
                    info.image.clone(),
                ));
            }
            if online {
                for pkey in &b.provider_order {
                    if let Some(list) = b.provider_lists.get(pkey) {
                        for info in list {
                            let prov = if info.provider.is_empty() {
                                pkey.clone()
                            } else {
                                info.provider.clone()
                            };
                            let ident = if matches!(
                                prov.as_str(),
                                "ytmusic" | "yt" | "youtube" | "youtube-account"
                            ) {
                                public_playlist_key("url", &info.id)
                                    .unwrap_or_else(|| ("url".to_string(), info.id.clone()))
                            } else {
                                public_playlist_key(&prov, &info.id)
                                    .unwrap_or_else(|| (prov.clone(), info.id.clone()))
                            };
                            if !seen.insert(ident) {
                                continue;
                            }
                            let title = if info.name.is_empty() {
                                info.id.clone()
                            } else {
                                info.name.clone()
                            };
                            out.push((
                                title.clone(),
                                NavParams {
                                    provider: prov.clone(),
                                    id: info.id.clone(),
                                    name: title,
                                    ..Default::default()
                                },
                                format!("{}:{}", prov, info.id),
                                info.image.clone(),
                            ));
                        }
                    }
                }
            }
            out
        };

        let (show_import, artwork) = {
            let b = self.inner.borrow();
            let store = b.ctx.store();
            let act = b.spotify_blocked
                && store.connected()
                && store.supports("playlists")
                && store.supports("playlist_add");
            (act, b.ctx.artwork())
        };

        {
            let mut b = self.inner.borrow_mut();
            let old_rows: Vec<_> = b.playlist_rows.drain(..).collect();
            for old in old_rows {
                b.list.remove(&old.row);
            }
            for (title, params, art_key, image) in wanted {
                let subj = if !image.is_empty() {
                    ArtSubject::Url(image)
                } else {
                    ArtSubject::Placeholder {
                        key: art_key.clone(),
                        kind: "playlist".to_string(),
                    }
                };
                let row = build_sidebar_row(
                    &title,
                    None,
                    Some((&artwork, subj, &art_key)),
                    None,
                    None,
                    false,
                );
                let key = page_key("playlist", &params);
                b.list.append(&row);
                b.playlist_rows.push(RowMeta {
                    row,
                    page_id: "playlist".to_string(),
                    params,
                    section: "playlists".to_string(),
                    key,
                });
            }
            if show_import {
                let row = build_sidebar_row(
                    IMPORT_LABEL,
                    Some("music-import-symbolic"),
                    None,
                    Some(SPOTIFY_OWNER_PREMIUM),
                    None,
                    true,
                );
                b.list.append(&row);
                b.playlist_rows.push(RowMeta {
                    row,
                    page_id: IMPORT_ACTION.to_string(),
                    params: NavParams::default(),
                    section: "playlists".to_string(),
                    key: IMPORT_ACTION.to_string(),
                });
            }
        }
        self.select_key(selected_key.as_deref());
    }
}

fn build_sidebar_row(
    title: &str,
    icon_name: Option<&str>,
    art: Option<(&crate::artwork::ArtworkLoader, ArtSubject, &str)>,
    tooltip: Option<&str>,
    _section_hdr: Option<&str>,
    is_action: bool,
) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.add_css_class("music-sidebar-row");
    if is_action {
        row.add_css_class("music-sidebar-action");
        row.set_selectable(false);
    }
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 9);
    if let Some((loader, subj, key)) = art {
        row.add_css_class("with-art");
        let thumb = Artwork::new(20, 20, 4.0, false, true);
        thumb.set_subject(loader, subj, key, "playlist");
        thumb.set_valign(gtk::Align::Center);
        hbox.append(&thumb);
    } else {
        let img = gtk::Image::from_icon_name(icon_name.unwrap_or("music-note-symbolic"));
        img.set_pixel_size(16);
        img.add_css_class("music-sidebar-icon");
        hbox.append(&img);
    }
    let lbl = make_label(title, &["music-sidebar-label"], 0.0, true);
    lbl.set_hexpand(true);
    hbox.append(&lbl);
    row.set_child(Some(&hbox));
    if let Some(tip) = tooltip {
        row.set_tooltip_text(Some(tip));
    } else if title.chars().count() > 18 {
        row.set_tooltip_text(Some(title));
    }
    row
}

fn build_settings_button() -> (gtk::Button, gtk::Box, gtk::Box) {
    let btn = gtk::Button::new();
    btn.add_css_class("music-sidebar-row");
    btn.add_css_class("music-sidebar-settings");
    btn.set_has_frame(false);
    btn.set_tooltip_text(Some("サービス連携・設定"));

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 9);
    let img = gtk::Image::from_icon_name("music-settings-symbolic");
    img.set_pixel_size(16);
    img.add_css_class("music-sidebar-icon");
    hbox.append(&img);

    let lbl = make_label("サービス連携・設定", &["music-sidebar-label"], 0.0, true);
    lbl.set_hexpand(true);
    hbox.append(&lbl);

    let dots = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    dots.set_valign(gtk::Align::Center);
    let sp_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    sp_dot.add_css_class("music-sidebar-service-dot");
    sp_dot.set_size_request(6, 6);
    let yt_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    yt_dot.add_css_class("music-sidebar-service-dot");
    yt_dot.set_size_request(6, 6);
    dots.append(&sp_dot);
    dots.append(&yt_dot);
    hbox.append(&dots);

    btn.set_child(Some(&hbox));
    (btn, sp_dot, yt_dot)
}

fn build_status_button(ctx: &AppContext) -> (gtk::MenuButton, gtk::Label) {
    let btn = gtk::MenuButton::new();
    btn.add_css_class("music-sidebar-status");
    btn.set_has_frame(false);
    btn.set_direction(gtk::ArrowType::Up);
    btn.set_tooltip_text(Some("cliamp との接続"));

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.add_css_class("music-status-dot");
    dot.set_valign(gtk::Align::Center);
    dot.set_size_request(8, 8);
    hbox.append(&dot);

    let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
    texts.set_hexpand(true);
    let state_lbl = make_label("cliamp", &["music-status-title"], 0.0, true);
    let detail_lbl = make_label("", &["music-status-detail"], 0.0, true);
    texts.append(&state_lbl);
    texts.append(&detail_lbl);
    hbox.append(&texts);
    btn.set_child(Some(&hbox));

    let pop = gtk::Popover::new();
    pop.add_css_class("music-status-popover");
    pop.set_has_arrow(false);
    let grid = gtk::Grid::builder()
        .column_spacing(14)
        .row_spacing(6)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(8)
        .build();
    let heading = make_label("cliamp との接続", &["music-status-heading"], 0.0, false);
    grid.attach(&heading, 0, 0, 2, 1);

    let make_val = |selectable: bool| {
        let l = gtk::Label::new(Some("—"));
        l.set_xalign(0.0);
        l.set_wrap(true);
        l.set_wrap_mode(pango::WrapMode::Char);
        l.set_max_width_chars(34);
        l.set_selectable(selectable);
        l.add_css_class("music-status-value");
        l
    };
    let val_state = make_val(false);
    let val_socket = make_val(true);
    let val_api = make_val(false);
    let val_providers = make_val(false);

    for (r, (title, val)) in [
        ("状態", &val_state),
        ("ソケット", &val_socket),
        ("IPC", &val_api),
        ("プロバイダー", &val_providers),
    ]
    .iter()
    .enumerate()
    {
        let k = make_label(title, &["music-status-key"], 0.0, false);
        k.set_valign(gtk::Align::Start);
        grid.attach(&k, 0, (r + 1) as i32, 1, 1);
        grid.attach(*val, 1, (r + 1) as i32, 1, 1);
    }

    let pop_btns = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    pop_btns.set_margin_top(4);

    let reconnect = gtk::Button::with_label("接続を確かめる");
    reconnect.add_css_class("music-status-reconnect");
    reconnect.set_halign(gtk::Align::Start);
    {
        let client = ctx.client();
        let pop_c = pop.clone();
        reconnect.connect_clicked(move |_| {
            client.probe();
            client.poll_now();
            pop_c.popdown();
        });
    }
    pop_btns.append(&reconnect);

    let open_settings = gtk::Button::with_label("サービス連携を開く");
    open_settings.add_css_class("music-status-reconnect");
    open_settings.set_halign(gtk::Align::Start);
    {
        let ctx_s = ctx.clone();
        let pop_c = pop.clone();
        open_settings.connect_clicked(move |_| {
            pop_c.popdown();
            ctx_s.open_settings("");
        });
    }
    pop_btns.append(&open_settings);

    grid.attach(&pop_btns, 1, 5, 1, 1);
    pop.set_child(Some(&grid));
    btn.set_popover(Some(&pop));

    let last_state = Rc::new(Cell::new(""));
    let update = {
        let ctx = ctx.clone();
        let dot = dot.clone();
        let state_lbl = state_lbl.clone();
        let detail_lbl = detail_lbl.clone();
        let val_state = val_state.clone();
        let val_socket = val_socket.clone();
        let val_api = val_api.clone();
        let last_state = Rc::clone(&last_state);
        move || {
            let store = ctx.store();
            let st = store.status();
            let state_name: &'static str = if !store.connected() {
                "offline"
            } else if st.state == "stopped" && st.buffering {
                "loading"
            } else {
                match st.state.as_str() {
                    "playing" => "playing",
                    "paused" => "paused",
                    _ => "stopped",
                }
            };
            last_state.set(state_name);
            state_lbl.set_text(&format!("cliamp · {}", state_text(state_name)));
            for cls in ["playing", "paused", "stopped", "loading", "offline"] {
                if cls == state_name {
                    dot.add_css_class(cls);
                } else {
                    dot.remove_css_class(cls);
                }
            }
            let detail = if !store.connected() {
                "接続を待っています…".to_string()
            } else if store.api() >= 1 {
                format!("拡張 IPC · api {}", store.api())
            } else {
                "基本操作のみ · api 0".to_string()
            };
            detail_lbl.set_text(&detail);
            val_state.set_text(state_text(state_name));
            val_socket.set_text(&ctx.client().socket_path());
            val_api.set_text(&if !store.connected() {
                "—".to_string()
            } else if store.api() >= 1 {
                format!("api {} (拡張 IPC に対応)", store.api())
            } else {
                "api 0 (拡張なし。再生の操作だけ使えます)".to_string()
            });
        }
    };

    let u1 = update.clone();
    ctx.store().connect_state_changed(move || u1());
    let u2 = update.clone();
    ctx.store().connect_connection_changed(move || u2());
    let u3 = update.clone();
    ctx.store().connect_status_changed(move || u3());
    update();

    (btn, val_providers)
}
