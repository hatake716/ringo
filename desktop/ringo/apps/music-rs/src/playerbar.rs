//! 再生バー: 画面下に浮かぶガラスのカプセル (高さ 56、角は完全な丸)。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;

use crate::album::can_resolve_album;
use crate::artwork::ArtSubject;
use crate::common::monotonic_secs;
use crate::context::AppContext;
use crate::protocol::{
    format_time, fraction_to_volume, playback_error_tooltip, track_key, volume_fraction,
    VOLUME_MIN_DB,
};
use crate::widgets::{circle_button, make_label, toggle_circle, Artwork, ProgressLine};

pub const BAR_HEIGHT: i32 = 56;
pub const ART_SIZE: i32 = 36;
pub const WIDE_ENOUGH: i32 = 620;
pub const NARROW: i32 = 480;
pub const TINY: i32 = 380;
const USER_HOLD: f64 = 1.2;
const SPEEDS: &[&str] = &["0.5", "0.75", "1.0", "1.25", "1.5", "2.0"];

fn speed_label(key: &str) -> String {
    let v: f64 = key.parse().unwrap_or(1.0);
    format!("{v}×")
}

struct BarData {
    ctx: AppContext,
    panel: RefCell<String>,
    syncing: Cell<bool>,
    preview: Cell<f64>,
    hover_times: Cell<bool>,
    volume_user_at: Cell<f64>,
    volume_syncing: Cell<bool>,
    track_sig: RefCell<Option<(String, i64)>>,
    tick_id: RefCell<Option<gtk::TickCallbackId>>,
    shuffle: gtk::ToggleButton,
    prev: gtk::Button,
    play: gtk::Button,
    play_img: gtk::Image,
    next: gtk::Button,
    repeat: gtk::ToggleButton,
    repeat_img: gtk::Image,
    now_stack: gtk::Stack,
    art: Artwork,
    title_label: gtk::Label,
    star: gtk::Image,
    live_badge: gtk::Label,
    sub_stack: gtk::Stack,
    problem_icon: gtk::Image,
    subtitle_label: gtk::Label,
    elapsed_label: gtk::Label,
    remaining_label: gtk::Label,
    progress: ProgressLine,
    lyrics_btn: gtk::ToggleButton,
    queue_btn: gtk::ToggleButton,
    output_btn: gtk::MenuButton,
    device_items: gio::Menu,
    volume_btn: gtk::MenuButton,
    volume_scale: gtk::Scale,
    actions: gio::SimpleActionGroup,
}

#[derive(Clone)]
pub struct PlayerBar {
    pub widget: adw::BreakpointBin,
    d: Rc<BarData>,
}

impl PlayerBar {
    pub fn new(ctx: AppContext) -> Self {
        let bin = adw::BreakpointBin::new();
        bin.add_css_class("music-player-bar-bin");
        bin.set_size_request(300, BAR_HEIGHT);
        bin.set_valign(gtk::Align::End);

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        bar.add_css_class("music-player-bar");
        bar.add_css_class("music-glass");
        bar.set_size_request(-1, BAR_HEIGHT);

        // 1. トランスポート
        let transport = gtk::Box::new(gtk::Orientation::Horizontal, 1);
        transport.add_css_class("music-bar-transport");
        transport.set_valign(gtk::Align::Center);

        let (shuffle, sh_img) = toggle_circle("music-shuffle-symbolic", "シャッフル", 26);
        sh_img.set_pixel_size(13);
        let (prev, prev_img) = circle_button("music-previous-symbolic", "前へ", 32, true);
        prev_img.set_pixel_size(18);
        let (play, play_img) = circle_button("music-play-symbolic", "再生", 36, true);
        play_img.set_pixel_size(22);
        play.add_css_class("music-bar-play");
        let (next, next_img) = circle_button("music-next-symbolic", "次へ", 32, true);
        next_img.set_pixel_size(18);
        let (repeat, repeat_img) = toggle_circle("music-repeat-symbolic", "リピート", 26);
        repeat_img.set_pixel_size(13);

        for w in [
            shuffle.upcast_ref::<gtk::Widget>(),
            prev.upcast_ref(),
            play.upcast_ref(),
            next.upcast_ref(),
            repeat.upcast_ref(),
        ] {
            w.add_css_class("music-bar-button");
            transport.append(w);
        }
        bar.append(&transport);

        // 2-5. 再生中の曲
        let now_stack = gtk::Stack::new();
        now_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        now_stack.set_transition_duration(160);
        now_stack.set_hexpand(true);
        now_stack.add_css_class("music-bar-now");
        bar.append(&now_stack);

        let now = gtk::Overlay::new();
        now.set_hexpand(true);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.add_css_class("music-bar-now-row");
        row.set_valign(gtk::Align::Center);
        row.set_margin_start(12);
        row.set_margin_end(4);

        let art_btn = gtk::MenuButton::new();
        art_btn.add_css_class("music-bar-art");
        art_btn.set_direction(gtk::ArrowType::Up);
        art_btn.set_tooltip_text(Some("ミニプレーヤー / フルスクリーンプレーヤー"));
        let art_overlay = gtk::Overlay::new();
        let art = Artwork::new(ART_SIZE, ART_SIZE, 5.0, false, true);
        art_overlay.set_child(Some(&art));
        let expand = gtk::Image::from_icon_name("music-fullscreen-symbolic");
        expand.set_pixel_size(14);
        expand.add_css_class("music-bar-art-expand");
        expand.set_can_target(false);
        art_overlay.add_overlay(&expand);
        art_btn.set_child(Some(&art_overlay));
        let art_menu = gio::Menu::new();
        art_menu.append(Some("ミニプレーヤー"), Some("app.miniplayer"));
        art_menu.append(Some("フルスクリーンプレーヤー"), Some("app.fullscreen-player"));
        art_menu.append(Some("この曲をプレイリストに追加…"), Some("bar.save-song"));
        art_menu.append(Some("アルバムをプレイリストに追加…"), Some("bar.save-album"));
        art_btn.set_menu_model(Some(&art_menu));
        row.append(&art_btn);

        let texts = gtk::Box::new(gtk::Orientation::Vertical, 1);
        texts.set_valign(gtk::Align::Center);
        texts.set_hexpand(true);

        let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let title_label = make_label("", &["music-bar-title"], 0.0, true);
        title_label.set_width_chars(-1);
        title_label.set_max_width_chars(-1);
        title_label.set_hexpand(false);
        title_row.append(&title_label);

        let star = gtk::Image::from_icon_name("music-star-symbolic");
        star.set_pixel_size(10);
        star.add_css_class("music-bar-star");
        star.set_valign(gtk::Align::Center);
        star.set_visible(false);
        title_row.append(&star);

        let live_badge = make_label("ライブ", &["music-bar-live"], 0.0, false);
        live_badge.set_valign(gtk::Align::Center);
        live_badge.set_visible(false);
        title_row.append(&live_badge);
        texts.append(&title_row);

        let sub_stack = gtk::Stack::new();
        sub_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        sub_stack.set_transition_duration(140);
        sub_stack.set_hhomogeneous(false);
        sub_stack.set_vhomogeneous(true);

        let sub_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let problem_icon = gtk::Image::from_icon_name("music-warning-symbolic");
        problem_icon.set_pixel_size(11);
        problem_icon.add_css_class("music-bar-problem-icon");
        problem_icon.set_valign(gtk::Align::Center);
        problem_icon.set_visible(false);
        sub_row.append(&problem_icon);
        let subtitle_label = make_label("", &["music-bar-subtitle"], 0.0, true);
        subtitle_label.set_hexpand(true);
        sub_row.append(&subtitle_label);
        sub_stack.add_named(&sub_row, Some("subtitle"));

        let times = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let elapsed_label = make_label("0:00", &["music-bar-time", "music-numeric"], 0.0, false);
        elapsed_label.set_hexpand(true);
        let remaining_label = make_label("-0:00", &["music-bar-time", "music-numeric"], 1.0, false);
        times.append(&elapsed_label);
        times.append(&remaining_label);
        sub_stack.add_named(&times, Some("times"));
        texts.append(&sub_stack);
        row.append(&texts);

        let more = gtk::MenuButton::new();
        more.set_icon_name("music-more-symbolic");
        more.add_css_class("music-bar-icon");
        more.add_css_class("music-bar-more");
        more.set_direction(gtk::ArrowType::Up);
        more.set_tooltip_text(Some("その他"));
        more.set_valign(gtk::Align::Center);
        more.set_menu_model(Some(&build_more_menu()));
        row.append(&more);
        now.set_child(Some(&row));

        let progress = ProgressLine::new();
        progress.set_valign(gtk::Align::End);
        progress.set_margin_start(12);
        progress.set_margin_end(10);
        progress.set_margin_bottom(1);
        now.add_overlay(&progress);
        now_stack.add_named(&now, Some("track"));

        let idle = gtk::Image::from_icon_name("music-note-symbolic");
        idle.set_pixel_size(20);
        idle.add_css_class("music-bar-idle");
        idle.set_halign(gtk::Align::Center);
        idle.set_valign(gtk::Align::Center);
        now_stack.add_named(&idle, Some("idle"));
        now_stack.set_visible_child_name("idle");

        // 6. パネル・出力先・音量
        let side = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        side.add_css_class("music-bar-side");
        side.set_valign(gtk::Align::Center);

        let (lyrics_btn, lyr_img) = toggle_circle("music-lyrics-symbolic", "歌詞", 32);
        lyr_img.set_pixel_size(17);
        let (queue_btn, q_img) = toggle_circle("music-queue-symbolic", "次に再生", 32);
        q_img.set_pixel_size(17);
        for b in [&lyrics_btn, &queue_btn] {
            b.add_css_class("music-bar-button");
            b.add_css_class("music-bar-panel-toggle");
            side.append(b);
        }

        let output_btn = gtk::MenuButton::new();
        output_btn.set_icon_name("music-output-symbolic");
        output_btn.add_css_class("music-bar-icon");
        output_btn.set_direction(gtk::ArrowType::Up);
        output_btn.set_tooltip_text(Some("出力先"));
        let device_menu = gio::Menu::new();
        let device_items = gio::Menu::new();
        device_menu.append_section(Some("出力先"), &device_items);
        output_btn.set_menu_model(Some(&device_menu));
        side.append(&output_btn);

        let (volume_btn, volume_scale) = build_volume_button();
        side.append(&volume_btn);
        bar.append(&side);

        bin.set_child(Some(&bar));

        // Breakpoints
        let wide_bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            WIDE_ENOUGH as f64,
            adw::LengthUnit::Px,
        ));
        wide_bp.add_setter(&output_btn, "visible", Some(&false.to_value()));
        wide_bp.add_setter(&more, "visible", Some(&false.to_value()));
        bin.add_breakpoint(wide_bp);

        let narrow_bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            NARROW as f64,
            adw::LengthUnit::Px,
        ));
        narrow_bp.add_setter(&output_btn, "visible", Some(&false.to_value()));
        narrow_bp.add_setter(&more, "visible", Some(&false.to_value()));
        narrow_bp.add_setter(&sub_stack, "visible", Some(&false.to_value()));
        bin.add_breakpoint(narrow_bp);

        let tiny_bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            TINY as f64,
            adw::LengthUnit::Px,
        ));
        for w in [
            output_btn.upcast_ref::<gtk::Widget>(),
            more.upcast_ref(),
            sub_stack.upcast_ref(),
            lyrics_btn.upcast_ref(),
            queue_btn.upcast_ref(),
            shuffle.upcast_ref(),
            repeat.upcast_ref(),
        ] {
            tiny_bp.add_setter(w, "visible", Some(&false.to_value()));
        }
        bin.add_breakpoint(tiny_bp);

        // Actions ("bar.*")
        let actions = gio::SimpleActionGroup::new();
        let speed_act = gio::SimpleAction::new_stateful(
            "speed",
            Some(glib::VariantTy::STRING),
            &"1.0".to_variant(),
        );
        {
            let store = ctx.store();
            speed_act.connect_change_state(move |act, val| {
                if let Some(s) = val.and_then(|v| v.get::<String>()) {
                    if let Ok(f) = s.parse::<f64>() {
                        act.set_state(&s.to_variant());
                        store.set_speed(f);
                    }
                }
            });
        }
        actions.add_action(&speed_act);

        let device_act =
            gio::SimpleAction::new_stateful("device", Some(glib::VariantTy::STRING), &"".to_variant());
        {
            let ctx_c = ctx.clone();
            device_act.connect_change_state(move |act, val| {
                if let Some(name) = val.and_then(|v| v.get::<String>()) {
                    if name.is_empty() {
                        return;
                    }
                    let prev = act.state();
                    act.set_state(&name.to_variant());
                    let act_c = act.clone();
                    let ctx2 = ctx_c.clone();
                    ctx_c.store().set_device(
                        &name,
                        Some(Box::new(move |resp| {
                            if !resp.ok {
                                if let Some(p) = prev {
                                    act_c.set_state(&p);
                                }
                                ctx2.toast(&format!("出力先を切り替えられませんでした: {}", resp.message()));
                            }
                        })),
                    );
                }
            });
        }
        actions.add_action(&device_act);

        let loading_act = gio::SimpleAction::new("device-loading", None);
        loading_act.set_enabled(false);
        actions.add_action(&loading_act);

        let copy_act = gio::SimpleAction::new("copy-link", None);
        {
            let ctx_c = ctx.clone();
            copy_act.connect_activate(move |_, _| {
                if let Some(u) = ctx_c.store().current_track().and_then(|t| t.web_url()) {
                    ctx_c.copy_text(&u, Some("リンクをコピーしました"));
                }
            });
        }
        actions.add_action(&copy_act);

        let open_act = gio::SimpleAction::new("open-browser", None);
        {
            let ctx_c = ctx.clone();
            open_act.connect_activate(move |_, _| {
                if let Some(u) = ctx_c.store().current_track().and_then(|t| t.web_url()) {
                    ctx_c.open_uri(&u);
                }
            });
        }
        actions.add_action(&open_act);

        let save_song = gio::SimpleAction::new("save-song", None);
        {
            let ctx_c = ctx.clone();
            save_song.connect_activate(move |_, _| {
                if let Some(t) = ctx_c.store().current_track() {
                    ctx_c.choose_playlist(vec![t]);
                }
            });
        }
        actions.add_action(&save_song);

        let save_album = gio::SimpleAction::new("save-album", None);
        {
            let ctx_c = ctx.clone();
            save_album.connect_activate(move |_, _| {
                if let Some(t) = ctx_c.store().current_track() {
                    ctx_c.choose_album_for(&t);
                }
            });
        }
        actions.add_action(&save_album);
        bin.insert_action_group("bar", Some(&actions));

        let d = Rc::new(BarData {
            ctx: ctx.clone(),
            panel: RefCell::new(String::new()),
            syncing: Cell::new(false),
            preview: Cell::new(-1.0),
            hover_times: Cell::new(false),
            volume_user_at: Cell::new(0.0),
            volume_syncing: Cell::new(false),
            track_sig: RefCell::new(None),
            tick_id: RefCell::new(None),
            shuffle: shuffle.clone(),
            prev: prev.clone(),
            play: play.clone(),
            play_img,
            next: next.clone(),
            repeat: repeat.clone(),
            repeat_img,
            now_stack,
            art,
            title_label,
            star,
            live_badge,
            sub_stack,
            problem_icon,
            subtitle_label,
            elapsed_label,
            remaining_label,
            progress: progress.clone(),
            lyrics_btn: lyrics_btn.clone(),
            queue_btn: queue_btn.clone(),
            output_btn: output_btn.clone(),
            device_items,
            volume_btn: volume_btn.clone(),
            volume_scale: volume_scale.clone(),
            actions,
        });

        let pb = Self {
            widget: bin.clone(),
            d: Rc::clone(&d),
        };

        // ボタン接続
        {
            let st = ctx.store();
            prev.connect_clicked(move |_| st.prev());
        }
        {
            let st = ctx.store();
            play.connect_clicked(move |_| st.toggle());
        }
        {
            let st = ctx.store();
            next.connect_clicked(move |_| st.next());
        }
        {
            let pb_c = pb.clone();
            shuffle.connect_toggled(move |b| {
                if !pb_c.d.syncing.get() {
                    pb_c.d.ctx.store().set_shuffle(b.is_active());
                }
            });
        }
        {
            let pb_c = pb.clone();
            repeat.connect_clicked(move |_| {
                if !pb_c.d.syncing.get() {
                    pb_c.d.ctx.store().cycle_repeat();
                    pb_c.update_modes();
                }
            });
        }
        {
            let pb_c = pb.clone();
            lyrics_btn.connect_toggled(move |b| pb_c.on_panel_toggled("lyrics", b.is_active()));
        }
        {
            let pb_c = pb.clone();
            queue_btn.connect_toggled(move |b| pb_c.on_panel_toggled("queue", b.is_active()));
        }
        {
            let pb_c = pb.clone();
            progress.connect_seek(move |secs| {
                pb_c.d.ctx.store().seek_to(secs);
                pb_c.update_times();
            });
        }
        {
            let pb_c = pb.clone();
            progress.connect_preview(move |secs| {
                pb_c.d.preview.set(secs);
                pb_c.update_time_visibility();
                pb_c.update_times();
            });
        }
        {
            let pb_c = pb.clone();
            progress.connect_hover(move |hover| {
                pb_c.d.hover_times.set(hover);
                pb_c.update_time_visibility();
            });
        }
        {
            let pb_c = pb.clone();
            volume_scale.connect_value_changed(move |sc| {
                if pb_c.d.volume_syncing.get() {
                    return;
                }
                pb_c.d.volume_user_at.set(monotonic_secs());
                let db = fraction_to_volume(sc.value());
                pb_c.d.ctx.store().set_volume_db(db);
            });
        }
        {
            let pb_c = pb.clone();
            let scroll = gtk::EventControllerScroll::new(
                gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
            );
            scroll.connect_scroll(move |_, _, dy| {
                let step = if dy < 0.0 { 2.0 } else { -2.0 };
                pb_c.d.volume_user_at.set(monotonic_secs());
                pb_c.d.ctx.store().volume_step(step);
                glib::Propagation::Stop
            });
            volume_btn.add_controller(scroll);
        }
        {
            let pb_c = pb.clone();
            output_btn.connect_active_notify(move |btn| {
                if btn.is_active() {
                    pb_c.load_devices();
                }
            });
        }

        // Store シグナル接続
        {
            let pb_c = pb.clone();
            ctx.store().connect_status_changed(move || pb_c.update_all());
        }
        {
            let pb_c = pb.clone();
            ctx.store().connect_track_changed(move || pb_c.update_all());
        }
        {
            let pb_c = pb.clone();
            ctx.store().connect_state_changed(move || pb_c.update_all());
        }
        {
            let pb_c = pb.clone();
            ctx.store().connect_connection_changed(move || pb_c.update_all());
        }

        // Tick for smooth progress bar
        {
            let pb_c = pb.clone();
            bin.connect_map(move |_| pb_c.update_ticking());
        }
        {
            let pb_c = pb.clone();
            bin.connect_unmap(move |_| pb_c.stop_ticking());
        }

        pb.update_all();
        pb
    }

    pub fn set_panel(&self, name: &str) {
        *self.d.panel.borrow_mut() = name.to_string();
        self.d.syncing.set(true);
        self.d.lyrics_btn.set_active(name == "lyrics");
        self.d.queue_btn.set_active(name == "queue");
        self.d.syncing.set(false);
    }

    fn on_panel_toggled(&self, name: &str, active: bool) {
        if self.d.syncing.get() {
            return;
        }
        let cur = self.d.panel.borrow().clone();
        if active {
            self.d.ctx.toggle_panel(name);
        } else if cur == name {
            self.d.ctx.toggle_panel("");
        }
    }

    fn load_devices(&self) {
        self.d.device_items.remove_all();
        self.d
            .device_items
            .append(Some("出力先を取得中…"), Some("bar.device-loading"));
        let pb = self.clone();
        self.d.ctx.store().list_devices(move |devices, err| {
            pb.d.device_items.remove_all();
            if !err.is_empty() {
                pb.d.device_items.append(Some(&err), Some("bar.device-loading"));
                return;
            }
            if devices.is_empty() {
                pb.d.device_items
                    .append(Some("出力先がありません"), Some("bar.device-loading"));
                return;
            }
            for d in devices {
                let item = gio::MenuItem::new(Some(&d.label.replace('_', "__")), None);
                item.set_action_and_target_value(Some("bar.device"), Some(&d.name.to_variant()));
                pb.d.device_items.append_item(&item);
                if d.active {
                    if let Some(act) = pb.d.actions.lookup_action("device").and_downcast::<gio::SimpleAction>() {
                        act.set_state(&d.name.to_variant());
                    }
                }
            }
        });
    }

    pub fn update_all(&self) {
        self.update_connection();
        self.update_track();
        self.update_modes();
        self.update_volume();
        self.update_times();
        self.update_ticking();
    }

    fn update_connection(&self) {
        let on = self.d.ctx.store().connected();
        for w in [
            self.d.shuffle.upcast_ref::<gtk::Widget>(),
            self.d.prev.upcast_ref(),
            self.d.play.upcast_ref(),
            self.d.next.upcast_ref(),
            self.d.repeat.upcast_ref(),
            self.d.output_btn.upcast_ref(),
            self.d.volume_btn.upcast_ref(),
        ] {
            w.set_sensitive(on);
        }
        if on {
            self.widget.remove_css_class("offline");
        } else {
            self.widget.add_css_class("offline");
        }
    }

    fn update_track(&self) {
        let store = self.d.ctx.store();
        let st = store.status();
        let has_track = store.connected() && st.track.is_some();
        self.d
            .now_stack
            .set_visible_child_name(if has_track { "track" } else { "idle" });

        let sig = st
            .track
            .as_ref()
            .map(|t| (t.path.clone(), st.index));
        let changed = *self.d.track_sig.borrow() != sig;
        if changed {
            *self.d.track_sig.borrow_mut() = sig;
            if let Some(ref tr) = st.track {
                let key = track_key(Some(tr));
                let kind = if tr.live { "station" } else { "track" };
                self.d
                    .art
                    .set_subject(&self.d.ctx.artwork(), ArtSubject::Track(tr.clone()), &key, kind);
            } else {
                self.d.art.clear();
            }
        }

        self.d.title_label.set_text(&st.display_title());
        self.d
            .star
            .set_visible(st.track.as_ref().map(|t| t.bookmark).unwrap_or(false));
        self.d.live_badge.set_visible(st.is_live());

        let problem = st.playback_problem();
        self.d.problem_icon.set_visible(problem.is_some());
        if let Some((ref short, ref detail)) = problem {
            self.d.subtitle_label.add_css_class("problem");
            self.d
                .subtitle_label
                .set_tooltip_text(Some(&playback_error_tooltip(short, detail)));
        } else {
            self.d.subtitle_label.remove_css_class("problem");
            self.d.subtitle_label.set_tooltip_text(None);
        }
        self.d.subtitle_label.set_text(&st.display_subtitle());

        let url_ok = st.track.as_ref().and_then(|t| t.web_url()).is_some();
        let can_save = store.connected()
            && store.supports("playlist_add")
            && st
                .track
                .as_ref()
                .map(|t| !t.path.is_empty() && !t.live && !t.unplayable)
                .unwrap_or(false);
        let can_album = can_save
            && st
                .track
                .as_ref()
                .map(can_resolve_album)
                .unwrap_or(false);
        for (name, en) in [
            ("copy-link", url_ok),
            ("open-browser", url_ok),
            ("save-song", can_save),
            ("save-album", can_album),
        ] {
            if let Some(a) = self.d.actions.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                a.set_enabled(en);
            }
        }
        self.d.progress.set_visible(has_track && !st.is_live());
        self.d.progress.set_seekable(store.can_seek());
    }

    fn update_modes(&self) {
        let st = self.d.ctx.store().status();
        self.d.syncing.set(true);
        self.d.shuffle.set_active(st.shuffle);
        let rep_active = st.repeat != "off";
        self.d.repeat.set_active(rep_active);
        self.d.repeat_img.set_icon_name(Some(if st.repeat == "one" {
            "music-repeat-one-symbolic"
        } else {
            "music-repeat-symbolic"
        }));
        let playing = st.state == "playing";
        self.d.play_img.set_icon_name(Some(if playing {
            "music-pause-symbolic"
        } else {
            "music-play-symbolic"
        }));
        self.d
            .play
            .set_tooltip_text(Some(if playing { "一時停止" } else { "再生" }));
        self.d.syncing.set(false);
    }

    fn update_volume(&self) {
        if monotonic_secs() - self.d.volume_user_at.get() < USER_HOLD {
            return;
        }
        let db = self.d.ctx.store().status().volume;
        self.d.volume_syncing.set(true);
        self.d.volume_scale.set_value(volume_fraction(db));
        self.d.volume_syncing.set(false);
        self.d.volume_btn.set_icon_name(if db <= VOLUME_MIN_DB + 0.1 {
            "music-volume-mute-symbolic"
        } else {
            "music-volume-symbolic"
        });
    }

    fn update_time_visibility(&self) {
        let show_times =
            (self.d.hover_times.get() || self.d.preview.get() >= 0.0) && self.d.ctx.store().can_seek();
        self.d
            .sub_stack
            .set_visible_child_name(if show_times { "times" } else { "subtitle" });
    }

    fn update_times(&self) {
        let store = self.d.ctx.store();
        let st = store.status();
        let preview = self.d.preview.get();
        let pos = if preview >= 0.0 {
            preview
        } else {
            store.position_now()
        };
        let dur = st.duration;
        self.d.progress.set_position(pos, dur);
        self.d.elapsed_label.set_text(&format_time(Some(pos)));
        if dur > 0.0 {
            self.d
                .remaining_label
                .set_text(&format!("-{}", format_time(Some((dur - pos).max(0.0)))));
        } else {
            self.d.remaining_label.set_text("--:--");
        }
    }

    fn update_ticking(&self) {
        let st = self.d.ctx.store().status();
        let want = self.widget.is_mapped() && st.state == "playing" && !st.buffering && !st.is_live();
        let has = self.d.tick_id.borrow().is_some();
        if want && !has {
            let pb = self.clone();
            let last_sec = Cell::new(-1i64);
            let id = self.widget.add_tick_callback(move |_, _| {
                let pos = pb.d.ctx.store().position_now();
                let dur = pb.d.ctx.store().status().duration;
                pb.d.progress.set_position(pos, dur);
                let sec = pos as i64;
                if sec != last_sec.get() {
                    last_sec.set(sec);
                    pb.d.elapsed_label.set_text(&format_time(Some(pos)));
                    if dur > 0.0 {
                        pb.d.remaining_label
                            .set_text(&format!("-{}", format_time(Some((dur - pos).max(0.0)))));
                    }
                }
                glib::ControlFlow::Continue
            });
            *self.d.tick_id.borrow_mut() = Some(id);
        } else if !want && has {
            self.stop_ticking();
        }
    }

    fn stop_ticking(&self) {
        if let Some(id) = self.d.tick_id.borrow_mut().take() {
            id.remove();
        }
    }
}

fn build_more_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let speeds = gio::Menu::new();
    for &key in SPEEDS {
        let item = gio::MenuItem::new(Some(&speed_label(key)), None);
        item.set_action_and_target_value(Some("bar.speed"), Some(&key.to_variant()));
        speeds.append_item(&item);
    }
    let first = gio::Menu::new();
    first.append_submenu(Some("再生速度"), &speeds);
    first.append(Some("イコライザ…"), Some("app.equalizer"));
    menu.append_section(None, &first);

    let second = gio::Menu::new();
    second.append(Some("再生中のリストを表示"), Some("app.reveal-current"));
    menu.append_section(None, &second);

    let save = gio::Menu::new();
    save.append(Some("この曲をプレイリストに追加…"), Some("bar.save-song"));
    save.append(Some("アルバムをプレイリストに追加…"), Some("bar.save-album"));
    menu.append_section(None, &save);

    let links = gio::Menu::new();
    links.append(Some("リンクをコピー"), Some("bar.copy-link"));
    links.append(Some("ブラウザで開く"), Some("bar.open-browser"));
    menu.append_section(None, &links);

    let prefs = gio::Menu::new();
    prefs.append(Some("サービス連携・設定…"), Some("app.settings"));
    menu.append_section(None, &prefs);
    menu
}

fn build_volume_button() -> (gtk::MenuButton, gtk::Scale) {
    let btn = gtk::MenuButton::new();
    btn.set_icon_name("music-volume-symbolic");
    btn.add_css_class("music-bar-icon");
    btn.set_direction(gtk::ArrowType::Up);
    btn.set_tooltip_text(Some("音量"));

    let pop = gtk::Popover::new();
    pop.add_css_class("music-volume-popover");
    pop.set_has_arrow(false);
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    hbox.set_margin_start(8);
    hbox.set_margin_end(8);
    hbox.set_margin_top(4);
    hbox.set_margin_bottom(4);

    let low = gtk::Image::from_icon_name("music-volume-mute-symbolic");
    low.set_pixel_size(14);
    low.add_css_class("music-volume-glyph");
    let high = gtk::Image::from_icon_name("music-volume-symbolic");
    high.set_pixel_size(16);
    high.add_css_class("music-volume-glyph");

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
    scale.set_draw_value(false);
    scale.set_size_request(170, -1);
    scale.add_css_class("music-volume-scale");

    hbox.append(&low);
    hbox.append(&scale);
    hbox.append(&high);
    pop.set_child(Some(&hbox));
    btn.set_popover(Some(&pop));
    (btn, scale)
}
