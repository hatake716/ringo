//! Fan Controls main page (paired with `apps/services-rs/crates/fan-studio-daemon`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use app_common::{make_box, make_label};
use serde_json::{json, Map, Value};

use crate::fan_backend::{BackendEvent, BackendWorker};
use crate::fan_card::FanCard;
use crate::fan_core::{
    preset_config, validate_config, ControlMetadata, Draft, ProfileFileData, ProfileStore,
    StartupProfile, PRESET_NAMES,
};
use crate::fan_dialogs::CurveDialog;
use crate::fan_widgets::Sparkline;
use crate::proc_util::run_command_timeout;
use crate::scale::{scaled_spacing, LayoutState};

struct MetricCard {
    root: gtk::Box,
    label: gtk::Label,
    spark: Sparkline,
}

pub struct FanControls {
    pub widget: gtk::Box,
    pub toolbar: gtk::Box,
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    on_quit: Rc<dyn Fn()>,
    setup_path: Option<String>,
    startup_profile: RefCell<Option<StartupProfile>>,
    background: bool,

    store: RefCell<ProfileStore>,
    data: RefCell<ProfileFileData>,
    profile_keys: RefCell<Vec<String>>,
    profile_syncing: Cell<bool>,
    connected: Cell<bool>,
    snapshot: RefCell<Value>,
    closing: Cell<bool>,
    setup_busy: Cell<bool>,
    last_history: Cell<Option<Instant>>,

    cards: RefCell<BTreeMap<String, Rc<FanCard>>>,
    histories: RefCell<HashMap<String, Vec<Option<f64>>>>,
    metric_widgets: RefCell<HashMap<String, MetricCard>>,
    sensor_rows: RefCell<HashMap<String, gtk::Label>>,

    status_banner: gtk::Box,
    status_icon: gtk::Image,
    status_label: gtk::Label,
    setup_btn: gtk::Button,
    refresh_btn: gtk::Button,
    restore_btn: gtk::Button,
    quit_btn: gtk::Button,
    menu_btn: gtk::MenuButton,
    menu_restore_btn: gtk::Button,
    content: gtk::Box,
    profile_bar: gtk::Box,
    apply_profile_btn: gtk::Button,
    profile_dropdown: gtk::DropDown,
    profile_entry: gtk::Entry,
    thermal_flow: gtk::FlowBox,
    fan_flow: gtk::FlowBox,
    empty_fans_card: gtk::Box,
    empty_fans_detail: gtk::Label,
    sensor_box: gtk::Box,
    empty_sensors_row: gtk::Box,
    last_layout: Cell<LayoutState>,

    worker: RefCell<Option<BackendWorker>>,
}

impl FanControls {
    pub fn new(
        window: adw::ApplicationWindow,
        toast_overlay: adw::ToastOverlay,
        on_quit: Rc<dyn Fn()>,
        setup_path: Option<String>,
        startup_profile: Option<StartupProfile>,
        background: bool,
    ) -> Rc<Self> {
        let mut store = ProfileStore::new(None);
        let data = store.load();

        let widget = make_box(true, 0, "");
        let toolbar = make_box(false, 6, "");
        toolbar.set_valign(gtk::Align::Center);
        let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh_btn.add_css_class("flat");
        refresh_btn.add_css_class("sm-toolbar-btn");
        refresh_btn.set_tooltip_text(Some("状態を更新"));
        let restore_btn = gtk::Button::with_label("すべて元に戻す");
        restore_btn.add_css_class("sm-header-action");
        let quit_btn = gtk::Button::with_label("終了して元に戻す");
        quit_btn.add_css_class("sm-header-action");
        let menu_pop = gtk::Popover::new();
        let menu_box = make_box(true, 2, "sm-ctx-menu");
        let menu_restore_btn = gtk::Button::with_label("すべて元に戻す");
        menu_restore_btn.add_css_class("flat");
        menu_restore_btn.add_css_class("sm-ctx-item");
        if let Some(lbl) = menu_restore_btn.child().and_downcast::<gtk::Label>() {
            lbl.set_xalign(0.0);
        }
        let menu_quit_btn = gtk::Button::with_label("終了して元に戻す");
        menu_quit_btn.add_css_class("flat");
        menu_quit_btn.add_css_class("sm-ctx-item");
        if let Some(lbl) = menu_quit_btn.child().and_downcast::<gtk::Label>() {
            lbl.set_xalign(0.0);
        }
        menu_box.append(&menu_restore_btn);
        menu_box.append(&menu_quit_btn);
        menu_pop.set_child(Some(&menu_box));
        let menu_btn = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("ファン操作")
            .popover(&menu_pop)
            .visible(false)
            .build();
        menu_btn.add_css_class("flat");
        menu_btn.add_css_class("sm-toolbar-btn");
        toolbar.append(&restore_btn);
        toolbar.append(&quit_btn);
        toolbar.append(&menu_btn);
        toolbar.append(&refresh_btn);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .build();
        let clamp = adw::Clamp::builder()
            .maximum_size(980)
            .tightening_threshold(600)
            .build();
        let content = make_box(true, 16, "sm-page");
        clamp.set_child(Some(&content));
        scrolled.set_child(Some(&clamp));
        widget.append(&scrolled);

        let heading = make_box(true, 4, "");
        heading.append(&make_label("ファンコントロール", "sm-page-title", true, false, false));
        heading.append(&make_label(
            "温度センサーの監視と PWM ファンのプロファイル・温度カーブ制御",
            "sm-page-subtitle",
            true,
            false,
            false,
        ));
        content.append(&heading);

        let status_banner = make_box(false, 12, "sm-status-banner warn");
        status_banner.set_valign(gtk::Align::Center);
        let status_top = make_box(false, 12, "");
        status_top.set_hexpand(true);
        status_top.set_valign(gtk::Align::Center);
        let status_icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
        status_icon.set_pixel_size(20);
        status_icon.set_valign(gtk::Align::Center);
        let status_label = gtk::Label::new(Some("接続待ち"));
        status_label.set_hexpand(true);
        status_label.set_xalign(0.0);
        status_label.set_wrap(true);
        status_label.add_css_class("sm-detail");
        status_label.add_css_class("semibold");
        status_top.append(&status_icon);
        status_top.append(&status_label);
        let setup_btn = gtk::Button::with_label("初期設定 (管理者認証)");
        setup_btn.set_valign(gtk::Align::Center);
        setup_btn.set_halign(gtk::Align::End);
        status_banner.append(&status_top);
        status_banner.append(&setup_btn);
        content.append(&status_banner);

        let mut profile_keys: Vec<String> = PRESET_NAMES.iter().map(|s| (*s).to_string()).collect();
        for name in data.profiles.keys() {
            if !profile_keys.contains(name) {
                profile_keys.push(name.clone());
            }
        }
        let key_refs: Vec<&str> = profile_keys.iter().map(String::as_str).collect();
        let profile_dropdown = gtk::DropDown::from_strings(&key_refs);
        profile_dropdown.set_selected(0);
        if let Some(ref sp) = startup_profile {
            if let Some(ref pname) = sp.name {
                if let Some(idx) = profile_keys.iter().position(|k| k == pname) {
                    profile_dropdown.set_selected(idx as u32);
                }
            }
        }
        let profile_entry = gtk::Entry::builder()
            .placeholder_text("プロファイル名")
            .max_length(40)
            .width_chars(8)
            .hexpand(true)
            .build();
        let save_btn = gtk::Button::with_label("保存");
        let apply_profile_btn = gtk::Button::with_label("プロファイルを適用");
        apply_profile_btn.add_css_class("suggested-action");

        let profile_card = make_box(true, 10, "sm-card");
        profile_card.append(&make_label("プロファイル", "sm-section-title", false, false, false));
        let profile_bar = make_box(false, 8, "");
        let profile_inputs = make_box(false, 8, "");
        profile_inputs.set_hexpand(true);
        profile_inputs.append(&profile_dropdown);
        profile_inputs.append(&profile_entry);
        let profile_actions = make_box(false, 8, "");
        profile_actions.set_halign(gtk::Align::End);
        profile_actions.append(&save_btn);
        profile_actions.append(&apply_profile_btn);
        profile_bar.append(&profile_inputs);
        profile_bar.append(&profile_actions);
        profile_card.append(&profile_bar);
        content.append(&profile_card);

        let thermal_flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(3)
            .homogeneous(true)
            .row_spacing(12)
            .column_spacing(12)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        content.append(&thermal_flow);

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        let switcher = gtk::StackSwitcher::builder()
            .stack(&stack)
            .halign(gtk::Align::Center)
            .build();
        switcher.add_css_class("sm-segmented");
        content.append(&switcher);

        let fan_page = make_box(true, 12, "");
        let fan_flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(2)
            .homogeneous(true)
            .row_spacing(14)
            .column_spacing(14)
            .valign(gtk::Align::Start)
            .build();
        let empty_fans_card = make_box(true, 6, "sm-card");
        empty_fans_card.append(&make_label(
            "制御可能な PWM ファンは検出されていません",
            "sm-section-title",
            true,
            false,
            false,
        ));
        let empty_fans_detail = make_label(
            "ハードウェアのファンコントローラーを確認しています…",
            "sm-muted",
            true,
            false,
            false,
        );
        empty_fans_card.append(&empty_fans_detail);
        fan_page.append(&fan_flow);
        fan_page.append(&empty_fans_card);

        let sensor_box = make_box(true, 0, "sm-grouped-list");
        let empty_sensors_row = make_box(true, 4, "sm-list-row");
        empty_sensors_row.append(&make_label(
            "温度・回転数センサーは検出されていません",
            "sm-section-title",
            true,
            false,
            false,
        ));
        empty_sensors_row.append(&make_label(
            "仮想環境やセンサー未公開の機種では取得できません。実機で hwmon モジュールが未読込の場合は、上部の「初期設定 (管理者認証)」をお試しください。",
            "sm-muted",
            true,
            false,
            false,
        ));
        sensor_box.append(&empty_sensors_row);
        stack.add_titled(&fan_page, Some("fans"), "ファン");
        stack.add_titled(&sensor_box, Some("sensors"), "センサー");
        content.append(&stack);

        let footnote = make_label(
            "回転数入力は、接続を確認してから各カードで選択してください。",
            "sm-caption",
            true,
            false,
            false,
        );
        content.append(&footnote);

        let load_err = store.error.clone();
        let fc = Rc::new(Self {
            widget,
            toolbar,
            window,
            toast_overlay,
            on_quit,
            setup_path,
            startup_profile: RefCell::new(startup_profile),
            background,
            store: RefCell::new(store),
            data: RefCell::new(data),
            profile_keys: RefCell::new(profile_keys),
            profile_syncing: Cell::new(false),
            connected: Cell::new(false),
            snapshot: RefCell::new(Value::Null),
            closing: Cell::new(false),
            setup_busy: Cell::new(false),
            last_history: Cell::new(None),
            cards: RefCell::new(BTreeMap::new()),
            histories: RefCell::new(HashMap::new()),
            metric_widgets: RefCell::new(HashMap::new()),
            sensor_rows: RefCell::new(HashMap::new()),
            status_banner,
            status_icon,
            status_label,
            setup_btn: setup_btn.clone(),
            refresh_btn: refresh_btn.clone(),
            restore_btn: restore_btn.clone(),
            quit_btn: quit_btn.clone(),
            menu_btn,
            menu_restore_btn: menu_restore_btn.clone(),
            content,
            profile_bar,
            apply_profile_btn: apply_profile_btn.clone(),
            profile_dropdown: profile_dropdown.clone(),
            profile_entry,
            thermal_flow,
            fan_flow,
            empty_fans_card,
            empty_fans_detail,
            sensor_box,
            empty_sensors_row,
            last_layout: Cell::new(LayoutState::default()),
            worker: RefCell::new(None),
        });

        let (tx, rx) = std::sync::mpsc::channel::<BackendEvent>();
        let worker = BackendWorker::start(Box::new(move |ev| {
            let _ = tx.send(ev);
        }));
        *fc.worker.borrow_mut() = Some(worker);

        {
            let f = fc.clone();
            glib::timeout_add_local(Duration::from_millis(50), move || {
                while let Ok(ev) = rx.try_recv() {
                    if ev.op == "closed" {
                        (f.on_quit)();
                        return glib::ControlFlow::Break;
                    }
                    f.on_result_main(ev);
                }
                if f.closing.get() {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Continue
                }
            });
        }

        {
            let f = fc.clone();
            refresh_btn.connect_clicked(move |_| {
                if let Some(ref w) = *f.worker.borrow() {
                    w.submit("status", Map::new());
                }
            });
        }
        {
            let f = fc.clone();
            restore_btn.connect_clicked(move |_| {
                if let Some(ref w) = *f.worker.borrow() {
                    w.submit("release_all", Map::new());
                }
            });
        }
        {
            let f = fc.clone();
            quit_btn.connect_clicked(move |_| f.close());
        }
        {
            let f = fc.clone();
            let pop = menu_pop.clone();
            menu_restore_btn.connect_clicked(move |_| {
                pop.popdown();
                if let Some(ref w) = *f.worker.borrow() {
                    w.submit("release_all", Map::new());
                }
            });
        }
        {
            let f = fc.clone();
            let pop = menu_pop;
            menu_quit_btn.connect_clicked(move |_| {
                pop.popdown();
                f.close();
            });
        }
        {
            let f = fc.clone();
            setup_btn.connect_clicked(move |_| f.on_setup());
        }
        {
            let f = fc.clone();
            profile_dropdown.connect_selected_notify(move |_| f.on_profile_selected());
        }
        {
            let f = fc.clone();
            save_btn.connect_clicked(move |_| f.on_save_profile());
        }
        {
            let f = fc.clone();
            apply_profile_btn.connect_clicked(move |_| f.on_apply_profile());
        }

        if let Some(e) = load_err {
            fc.toast(&format!("プロファイルを読み込めません: {e}"));
        }
        fc
    }

    pub fn apply_layout(&self, state: LayoutState) {
        self.last_layout.set(state);
        let compact_tb = state.content_width < 640;
        self.restore_btn.set_visible(!compact_tb);
        self.quit_btn.set_visible(!compact_tb);
        self.menu_btn.set_visible(compact_tb);
        self.toolbar
            .set_spacing(scaled_spacing(6, state.scale, 4));

        self.content
            .set_spacing(scaled_spacing(16, state.scale, 8));

        let stacked_banner = state.content_width < 520;
        self.status_banner.set_orientation(if stacked_banner {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        self.status_banner
            .set_spacing(scaled_spacing(12, state.scale, 8));

        let stacked_profile = state.content_width < 600;
        self.profile_bar.set_orientation(if stacked_profile {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        self.profile_bar
            .set_spacing(scaled_spacing(8, state.scale, 6));

        let thermal_cols = if state.content_width < 480 {
            1
        } else if state.content_width < 720 {
            2
        } else {
            3
        };
        self.thermal_flow.set_max_children_per_line(thermal_cols);
        let th_gap = scaled_spacing(12, state.scale, 7) as u32;
        self.thermal_flow.set_row_spacing(th_gap);
        self.thermal_flow.set_column_spacing(th_gap);

        let fan_cols = if state.content_width < 680 { 1 } else { 2 };
        self.fan_flow.set_max_children_per_line(fan_cols);
        let fan_gap = scaled_spacing(14, state.scale, 8) as u32;
        self.fan_flow.set_row_spacing(fan_gap);
        self.fan_flow.set_column_spacing(fan_gap);

        for mw in self.metric_widgets.borrow().values() {
            mw.spark.set_scale(state.scale);
        }
        for card in self.cards.borrow().values() {
            card.apply_layout(state);
        }
    }

    fn toast(&self, msg: &str) {
        let short: String = msg.chars().take(500).collect();
        self.toast_overlay.add_toast(adw::Toast::new(&short));
    }

    pub fn close(self: &Rc<Self>) {
        if self.closing.get() {
            return;
        }
        self.closing.set(true);
        if let Some(ref w) = *self.worker.borrow() {
            w.close();
        }
        let f = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(2500), move || {
            (f.on_quit)();
        });
    }

    pub fn shutdown_sync(&self) {
        if let Some(mut w) = self.worker.borrow_mut().take() {
            w.close();
            w.join();
        }
    }

    fn on_setup(self: &Rc<Self>) {
        if self.setup_busy.get() || self.closing.get() {
            return;
        }
        let Some(ref path) = self.setup_path else {
            self.toast("初期設定コマンドが見つかりません");
            return;
        };
        let path_c = path.clone();
        self.setup_busy.set(true);
        self.setup_btn.set_sensitive(false);

        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name("fan-setup".into())
            .spawn(move || {
                let res = match run_command_timeout(
                    "/run/wrappers/bin/pkexec",
                    &[&path_c],
                    None,
                    None,
                    Duration::from_secs(180),
                    64 * 1024,
                ) {
                    Ok(out) if out.status == 0 => Ok(()),
                    Ok(out) => Err(String::from_utf8_lossy(&out.stderr).into_owned()),
                    Err(e) => Err(e.to_string()),
                };
                let _ = tx.send(res);
            })
            .ok();

        let f = self.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            match rx.try_recv() {
                Ok(res) => {
                    f.setup_busy.set(false);
                    f.setup_btn.set_sensitive(true);
                    match res {
                        Ok(()) => f.toast("初期設定が完了しました"),
                        Err(m) => f.toast(&format!("初期設定に失敗しました: {m}")),
                    }
                    if let Some(ref w) = *f.worker.borrow() {
                        w.submit("status", Map::new());
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    f.setup_busy.set(false);
                    f.setup_btn.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn on_result_main(self: &Rc<Self>, ev: BackendEvent) {
        if self.closing.get() {
            return;
        }
        self.connected.set(ev.connected);
        let snap = ev.data.clone().unwrap_or(Value::Null);
        *self.snapshot.borrow_mut() = snap.clone();

        let snap_unsafe = snap.get("unsafe").and_then(Value::as_bool).unwrap_or(false);
        let snap_reason = snap.get("reason").and_then(Value::as_str).unwrap_or("");
        let recovery_pending = snap
            .get("recovery_pending")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let snap_error = snap.get("error").and_then(Value::as_str);

        let has_controls = snap
            .get("controls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());

        let (is_warn, reason_str) = if !ev.connected {
            (
                true,
                if ev.data.is_some() {
                    if has_controls {
                        "読み取り専用（バックエンド未接続）"
                    } else {
                        "読み取り専用 · 制御可能な PWM ファン未検出"
                    }
                } else {
                    "接続待ち"
                }
                .to_string(),
            )
        } else if snap_unsafe {
            (true, format!("温度保護: {snap_reason}"))
        } else if recovery_pending {
            (true, "復元待ち".to_string())
        } else if let Some(err) = snap_error {
            (true, format!("読み取り専用: {err}"))
        } else if !has_controls {
            (false, "接続済み · 制御可能な PWM ファンなし（センサー監視中）".to_string())
        } else {
            (false, "接続済み".to_string())
        };

        self.status_banner.remove_css_class("ok");
        self.status_banner.remove_css_class("warn");
        if is_warn {
            self.status_banner.add_css_class("warn");
            self.status_icon.set_icon_name(Some("dialog-warning-symbolic"));
        } else {
            self.status_banner.add_css_class("ok");
            self.status_icon.set_icon_name(Some("emblem-ok-symbolic"));
        }
        let bg_suffix = if self.background { " バックグラウンド制御" } else { "" };
        let mut status_text = format!("{reason_str}{bg_suffix}");

        let sys_profile = snap.get("system_profile").and_then(Value::as_object);
        if let Some(sp) = sys_profile {
            let p_name = sp.get("name").and_then(Value::as_str).unwrap_or("");
            let p_state = sp.get("state").and_then(Value::as_str).unwrap_or("");
            let state_text = match p_state {
                "active" => "有効",
                "pending" => "準備待ち",
                "overridden" => "一時変更中",
                "fault" => "復旧待ち",
                other => other,
            };
            status_text.push_str(&format!(" 起動時設定「{p_name}」: {state_text}"));
            if let Some(spe) = sp.get("error").and_then(Value::as_str) {
                let short: String = spe.chars().take(50).collect();
                status_text.push_str(&format!(" ({short})"));
            }
        }
        self.status_label.set_label(&status_text);

        self.setup_btn.set_visible(!ev.connected);
        self.setup_btn
            .set_sensitive(!self.setup_busy.get() && !self.closing.get());
        self.refresh_btn.set_sensitive(!self.closing.get());

        let managed = snap
            .get("session_overrides")
            .or_else(|| snap.get("managed"))
            .and_then(Value::as_array);
        let restore_active = ev.connected && managed.is_some_and(|m| !m.is_empty());
        let restore_lbl = if sys_profile.is_some() {
            "起動時設定へ戻す"
        } else {
            "すべて元に戻す"
        };
        self.restore_btn.set_sensitive(restore_active);
        self.restore_btn.set_label(restore_lbl);
        self.menu_restore_btn.set_sensitive(restore_active);
        self.menu_restore_btn.set_label(restore_lbl);

        let controls = snap.get("controls").and_then(Value::as_array);
        self.apply_profile_btn.set_sensitive(
            ev.connected
                && !is_warn
                && !recovery_pending
                && snap_error.is_none()
                && controls.is_some_and(|c| !c.is_empty()),
        );

        if ev.op != "status" {
            if let Some(err) = ev.error {
                self.toast(&err);
            }
        }

        let temps = snap.get("temperatures").and_then(Value::as_array);
        let mut temp_map: BTreeMap<String, (String, Option<f64>)> = BTreeMap::new();
        if let Some(tarr) = temps {
            for t in tarr {
                if let Some(tid) = t.get("id").and_then(Value::as_str) {
                    let name = t.get("name").and_then(Value::as_str).unwrap_or(tid).to_string();
                    let c = t.get("c").and_then(Value::as_f64).filter(|v| v.is_finite());
                    temp_map.insert(tid.to_string(), (name, c));
                }
            }
        }

        let mut metric_ids: Vec<String> = Vec::new();
        if temp_map.contains_key("cpu") {
            metric_ids.push("cpu".into());
        }
        for tid in temp_map.keys() {
            if tid.ends_with("-edge") {
                metric_ids.push(tid.clone());
            }
        }
        {
            let mut mwidgets = self.metric_widgets.borrow_mut();
            let active_metrics: HashSet<&str> = metric_ids.iter().map(String::as_str).collect();
            let stale_metrics: Vec<String> = mwidgets
                .keys()
                .filter(|k| !active_metrics.contains(k.as_str()))
                .cloned()
                .collect();
            for tid in stale_metrics {
                if let Some(mw) = mwidgets.remove(&tid) {
                    if let Some(parent) = mw.root.parent() {
                        self.thermal_flow.remove(&parent);
                    } else {
                        self.thermal_flow.remove(&mw.root);
                    }
                }
            }
            for tid in &metric_ids {
                if !mwidgets.contains_key(tid) {
                    let outer = make_box(true, 6, "sm-card sm-metric-card");
                    outer.set_hexpand(true);
                    outer.set_valign(gtk::Align::Start);

                    let hdr = make_label(&temp_map[tid].0, "sm-caption", false, false, true);
                    let cur = make_label("—", "sm-metric-value", false, false, false);
                    let spark = Sparkline::new();
                    spark.set_scale(self.last_layout.get().scale);

                    outer.append(&hdr);
                    outer.append(&cur);
                    outer.append(&spark.widget);
                    self.thermal_flow.append(&outer);
                    mwidgets.insert(
                        tid.clone(),
                        MetricCard {
                            root: outer,
                            label: cur,
                            spark,
                        },
                    );
                }
            }
            let now = Instant::now();
            let sample = self
                .last_history
                .get()
                .is_none_or(|t| now.duration_since(t).as_secs_f64() >= 1.0);
            for (tid, mw) in mwidgets.iter() {
                let c_val = temp_map.get(tid).and_then(|x| x.1);
                if let Some(c) = c_val {
                    mw.label.set_label(&format!("{c:.1} °C"));
                } else {
                    mw.label.set_label("— °C");
                }
                if sample {
                    let mut hmap = self.histories.borrow_mut();
                    let hist = hmap.entry(tid.clone()).or_default();
                    hist.push(c_val);
                    if hist.len() > 120 {
                        let d = hist.len() - 120;
                        hist.drain(0..d);
                    }
                    mw.spark.set_values(hist);
                }
            }
            if sample {
                self.last_history.set(Some(now));
            }
        }

        if let Some(carr) = controls {
            let mut cards = self.cards.borrow_mut();
            let active_cids: HashSet<&str> = carr
                .iter()
                .filter_map(|c| c.get("id").and_then(Value::as_str))
                .collect();
            let stale_cids: Vec<String> = cards
                .keys()
                .filter(|k| !active_cids.contains(k.as_str()))
                .cloned()
                .collect();
            for cid in stale_cids {
                if let Some(card) = cards.remove(&cid) {
                    if let Some(parent) = card.widget.parent() {
                        self.fan_flow.remove(&parent);
                    } else {
                        self.fan_flow.remove(&card.widget);
                    }
                }
            }
            let selected_name = self
                .profile_keys
                .borrow()
                .get(self.profile_dropdown.selected() as usize)
                .cloned();
            let data_borrow = self.data.borrow();

            for c in carr {
                let Some(cid) = c.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if !cards.contains_key(cid) {
                    let def_name = c.get("name").and_then(Value::as_str).unwrap_or(cid);
                    let f1 = self.clone();
                    let f2 = self.clone();
                    let f3 = self.clone();
                    let f4 = self.clone();
                    let card = FanCard::new(
                        cid,
                        def_name,
                        Rc::new(move |card| f1.on_apply(&card)),
                        Rc::new(move |card| f2.on_restore(&card)),
                        Rc::new(move |card| f3.on_edit(card)),
                        Rc::new(move |card| f4.on_metadata(&card)),
                    );
                    let mut draft = Draft::default_with_preset("標準");
                    if let Some(ref pname) = selected_name {
                        if let Some(preset) = preset_config(pname) {
                            draft.config = preset.to_value();
                        }
                        if let Some(saved) = data_borrow
                            .profiles
                            .get(pname)
                            .and_then(|a| a.get(cid))
                        {
                            draft = saved.clone();
                        }
                    }
                    let _ = card.set_draft(&draft);
                    if let Some(meta) = data_borrow.metadata.get(cid) {
                        card.set_metadata(&meta.alias, meta.pairing.as_deref());
                    }
                    card.apply_layout(self.last_layout.get());
                    self.fan_flow.append(&card.widget);
                    cards.insert(cid.to_string(), card);
                }
            }
            let snap_opt = if ev.data.is_some() { Some(&snap) } else { None };
            for card in cards.values() {
                card.update_snapshot(snap_opt, ev.connected);
            }
            let has_any = !cards.is_empty();
            self.fan_flow.set_visible(has_any);
            self.empty_fans_card.set_visible(!has_any);
            if !has_any {
                self.empty_fans_detail.set_label(if !ev.connected {
                    "ノート PC などファームウェア制御のみの機種では手動 PWM 制御は利用できません。マザーボードのセンサーモジュールが未読込の場合は、上部の「初期設定 (管理者認証)」をお試しください。検出された温度・回転数は「センサー」タブで確認できます。"
                } else {
                    "このハードウェアでは書き込み可能な PWM 出力が見つかりませんでした。検出された温度・回転数は「センサー」タブで確認できます。"
                });
            }
        } else {
            self.fan_flow.set_visible(false);
            self.empty_fans_card.set_visible(true);
            self.empty_fans_detail
                .set_label("ハードウェアのファンコントローラーを確認しています…");
        }

        let mut seen_keys = HashSet::new();
        {
            let mut srows = self.sensor_rows.borrow_mut();
            let mut update_sensor = |key: String, name: &str, text: String| {
                if let Some(lbl) = srows.get(&key) {
                    lbl.set_label(&text);
                } else {
                    let row = make_box(false, 12, "sm-list-row");
                    let nl = make_label(name, "sm-detail", false, false, true);
                    nl.set_hexpand(true);
                    let vl = make_label(&text, "sm-detail semibold", false, false, false);
                    vl.set_xalign(1.0);
                    row.append(&nl);
                    row.append(&vl);
                    self.sensor_box.append(&row);
                    srows.insert(key.clone(), vl);
                }
                seen_keys.insert(key);
            };
            if let Some(fans) = snap.get("fans").and_then(Value::as_array) {
                for f in fans {
                    let Some(fid) = f.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let name = f.get("name").and_then(Value::as_str).unwrap_or(fid);
                    let text = match f.get("rpm").and_then(Value::as_f64) {
                        None => "— RPM".into(),
                        Some(r) if r == 0.0 => "0 RPM / 停止・未接続".into(),
                        Some(r) => format!("{:.0} RPM", r),
                    };
                    update_sensor(format!("rpm:{fid}"), name, text);
                }
            }
            for (tid, (name, c)) in &temp_map {
                let text = match c {
                    Some(v) => format!("{v:.1} °C"),
                    None => "— °C".into(),
                };
                update_sensor(format!("temp:{tid}"), name, text);
            }
            for (k, lbl) in srows.iter() {
                if !seen_keys.contains(k) {
                    lbl.set_label("—");
                }
            }
            self.empty_sensors_row.set_visible(srows.is_empty());
        }

        if let Some(ref mut sp) = *self.startup_profile.borrow_mut() {
            if ev.connected && !is_warn && !recovery_pending && snap_error.is_none() {
                if let Some(carr) = controls {
                    if let Some(assigns) = sp.consume(ev.connected, carr) {
                        if let Some(ref w) = *self.worker.borrow() {
                            w.submit_batch(assigns);
                        }
                    }
                }
            }
        }
    }

    fn on_profile_selected(&self) {
        if self.profile_syncing.get() {
            return;
        }
        let idx = self.profile_dropdown.selected() as usize;
        let Some(name) = self.profile_keys.borrow().get(idx).cloned() else {
            return;
        };
        if let Some(preset) = preset_config(&name) {
            let val = preset.to_value();
            for card in self.cards.borrow().values() {
                let mut d = card.get_draft();
                d.config = val.clone();
                if let Err(e) = card.set_draft(&d) {
                    self.toast(&format!("エラー: {e}"));
                    return;
                }
            }
        } else if let Some(assigns) = self.data.borrow().profiles.get(&name) {
            for (cid, d) in assigns {
                if let Some(card) = self.cards.borrow().get(cid) {
                    if let Err(e) = card.set_draft(d) {
                        self.toast(&format!("エラー: {e}"));
                        return;
                    }
                }
            }
        }
        self.toast("下書きに読み込みました。適用するまでファンは変わりません。");
    }

    fn on_save_profile(&self) {
        let name = self.profile_entry.text().trim().to_string();
        if name.is_empty() {
            self.toast("プロファイル名を入力してください");
            return;
        }
        if preset_config(&name).is_some() {
            self.toast("プリセットと別の名前で保存してください");
            return;
        }
        let mut candidate = self.data.borrow().clone();
        let mut assigns = BTreeMap::new();
        for (cid, card) in self.cards.borrow().iter() {
            assigns.insert(cid.clone(), card.get_draft());
            candidate.metadata.insert(
                cid.clone(),
                ControlMetadata {
                    alias: card.get_alias(),
                    pairing: card.get_pairing(),
                },
            );
        }
        candidate.profiles.insert(name.clone(), assigns);
        if let Err(e) = self.store.borrow_mut().save(&candidate) {
            self.toast(&format!("保存できません: {e}"));
            return;
        }
        *self.data.borrow_mut() = candidate.clone();

        let mut keys: Vec<String> = PRESET_NAMES.iter().map(|s| (*s).to_string()).collect();
        for k in candidate.profiles.keys() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        let idx = keys.iter().position(|k| k == &name).unwrap_or(0) as u32;
        self.profile_syncing.set(true);
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        self.profile_dropdown
            .set_model(Some(&gtk::StringList::new(&refs)));
        self.profile_dropdown.set_selected(idx);
        *self.profile_keys.borrow_mut() = keys;
        self.profile_syncing.set(false);
        self.toast("プロファイルを保存しました");
    }

    fn available_sensors(&self) -> HashSet<String> {
        self.snapshot
            .borrow()
            .get("temperatures")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let c = e.get("c").and_then(Value::as_f64)?;
                        if c.is_finite() {
                            e.get("id").and_then(Value::as_str).map(String::from)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn on_apply_profile(&self) {
        let snap = self.snapshot.borrow();
        let is_bad = !self.connected.get()
            || snap.get("unsafe").and_then(Value::as_bool).unwrap_or(false)
            || snap.get("recovery_pending").and_then(Value::as_bool).unwrap_or(false)
            || !snap.get("error").is_none_or(Value::is_null)
            || self.closing.get();
        if is_bad {
            self.toast("現在は適用できません");
            return;
        }
        let available_sensors = self.available_sensors();
        let cur_ids: HashSet<String> = snap
            .get("controls")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|c| c.get("id").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        drop(snap);

        let mut assigns = BTreeMap::new();
        for (cid, card) in self.cards.borrow().iter() {
            if !cur_ids.contains(cid) {
                continue;
            }
            let mut draft = card.get_draft();
            if !matches!(draft.mode.as_str(), "original" | "fixed" | "curve") {
                self.toast("設定を確認してください: Invalid mode");
                return;
            }
            if !(30..=100).contains(&draft.percent) {
                self.toast("設定を確認してください: Percent out of range");
                return;
            }
            match validate_config(&draft.config, 30) {
                Ok(canonical) => {
                    if draft.mode == "curve" {
                        for src in &canonical.sources {
                            if !available_sensors.contains(src) {
                                self.toast("設定を確認してください: 選択した温度センサーを取得できません");
                                return;
                            }
                        }
                    }
                    draft.config = canonical.to_value();
                }
                Err(e) => {
                    self.toast(&format!("設定を確認してください: {e}"));
                    return;
                }
            }
            assigns.insert(cid.clone(), draft);
        }
        if !assigns.is_empty() {
            if let Some(ref w) = *self.worker.borrow() {
                w.submit_batch(assigns);
            }
        }
    }

    fn on_apply(&self, card: &FanCard) {
        let draft = card.get_draft();
        let snap = self.snapshot.borrow();
        let managed: Vec<&str> = snap
            .get("session_overrides")
            .or_else(|| snap.get("managed"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        if draft.mode == "original" {
            if self.connected.get() && managed.contains(&card.id.as_str()) {
                let mut m = Map::new();
                m.insert("id".into(), json!(card.id));
                if let Some(ref w) = *self.worker.borrow() {
                    w.submit("release", m);
                }
            } else {
                self.toast("この出力はアプリで制御していません");
            }
            return;
        }
        let is_bad = !self.connected.get()
            || snap.get("unsafe").and_then(Value::as_bool).unwrap_or(false)
            || snap.get("recovery_pending").and_then(Value::as_bool).unwrap_or(false)
            || !snap.get("error").is_none_or(Value::is_null)
            || self.closing.get();
        drop(snap);
        if is_bad {
            self.toast("現在は適用できません");
            return;
        }
        match draft.mode.as_str() {
            "fixed" => {
                if !(30..=100).contains(&draft.percent) {
                    self.toast("エラー: Percent out of range");
                    return;
                }
                let mut m = Map::new();
                m.insert("id".into(), json!(card.id));
                m.insert("percent".into(), json!(draft.percent));
                if let Some(ref w) = *self.worker.borrow() {
                    w.submit("set", m);
                }
            }
            "curve" => match validate_config(&draft.config, 30) {
                Ok(canonical) => {
                    let avail = self.available_sensors();
                    if canonical.sources.iter().any(|s| !avail.contains(s)) {
                        self.toast("エラー: センサー未検出");
                        return;
                    }
                    let mut m = Map::new();
                    m.insert("id".into(), json!(card.id));
                    m.insert("config".into(), canonical.to_value());
                    if let Some(ref w) = *self.worker.borrow() {
                        w.submit("configure", m);
                    }
                }
                Err(e) => self.toast(&format!("エラー: {e}")),
            },
            _ => self.toast("エラー: Unknown mode"),
        }
    }

    fn on_restore(&self, card: &FanCard) {
        let snap = self.snapshot.borrow();
        let managed: Vec<&str> = snap
            .get("session_overrides")
            .or_else(|| snap.get("managed"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if self.connected.get() && managed.contains(&card.id.as_str()) {
            let mut m = Map::new();
            m.insert("id".into(), json!(card.id));
            if let Some(ref w) = *self.worker.borrow() {
                w.submit("release", m);
            }
        } else {
            self.toast("この出力はアプリで制御していません");
        }
    }

    fn on_edit(self: &Rc<Self>, card: Rc<FanCard>) {
        let draft = card.get_draft();
        let temps = self
            .snapshot
            .borrow()
            .get("temperatures")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let f = self.clone();
        let c = card.clone();
        CurveDialog::show(
            &self.window,
            &draft.config,
            &temps,
            card.minimum_percent.get(),
            Rc::new(move |cfg| f.on_curve_saved(&c, cfg)),
        );
    }

    fn on_curve_saved(&self, card: &FanCard, cfg: Value) {
        match validate_config(&cfg, 30) {
            Ok(canonical) => {
                let mut d = card.get_draft();
                d.mode = "curve".into();
                d.config = canonical.to_value();
                match card.set_draft(&d) {
                    Ok(()) => self.toast("カーブを下書きに保存しました。「適用」で反映します。"),
                    Err(e) => self.toast(&format!("エラー: {e}")),
                }
            }
            Err(e) => self.toast(&format!("エラー: {e}")),
        }
    }

    fn on_metadata(&self, card: &FanCard) {
        let mut candidate = self.data.borrow().clone();
        candidate.metadata.insert(
            card.id.clone(),
            ControlMetadata {
                alias: card.get_alias(),
                pairing: card.get_pairing(),
            },
        );
        match self.store.borrow_mut().save(&candidate) {
            Ok(()) => *self.data.borrow_mut() = candidate,
            Err(e) => self.toast(&format!("名前・回転数入力を保存できません: {e}")),
        }
    }
}
