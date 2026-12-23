#[allow(dead_code)]
mod backend;
mod matugen;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;

use backend::{
    color_hex, mode_key_from_id, mode_label_from_key, parse_color, speed_percent, speed_to_raw,
    Controller, DeviceState, ZoneState, ZoneTarget, COLOR_MODES, MODES, ZONE_NAMES,
};

const APP_ID: &str = "io.github.hatake716.SteelLegendRGB";
const ALL_LABEL: &str = "すべての照明";
const MIXED_LABEL: &str = "複数の設定";
const UNKNOWN_LABEL: &str = "未対応の効果";
const DEMO_BANNER: &str = "デモ表示・実機には送信しません";

struct LightingWindow {
    window: adw::ApplicationWindow,
    demo: bool,
    demo_state: RefCell<Option<DeviceState>>,
    state: RefCell<Option<DeviceState>>,
    busy: Cell<bool>,
    connected: Cell<bool>,
    loading: Cell<bool>,
    color_valid: Cell<bool>,
    last_error: RefCell<String>,
    current_text: RefCell<String>,
    zone_ids: RefCell<Vec<Option<u8>>>, // None = all
    mode_keys: RefCell<Vec<Option<String>>>,

    refresh_button: gtk::Button,
    banner: adw::Banner,
    status_label: gtk::Label,
    zone_row: adw::ComboRow,
    mode_row: adw::ComboRow,
    color_row: adw::ActionRow,
    color_button: gtk::ColorDialogButton,
    color_entry: gtk::Entry,
    preset_box: gtk::Box,
    brightness_row: adw::ActionRow,
    brightness_scale: gtk::Scale,
    speed_row: adw::ActionRow,
    speed_scale: gtk::Scale,
    apply_button: gtk::Button,
    off_button: gtk::Button,
    save_button: gtk::Button,
}

impl LightingWindow {
    fn new(app: &adw::Application, demo: bool) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Steel Legend ライティング")
            .default_width(760)
            .default_height(900)
            .build();
        window.set_size_request(660, -1);

        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let refresh_button = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh_button.set_tooltip_text(Some("再読み込み"));
        header.pack_end(&refresh_button);
        toolbar.add_top_bar(&header);

        let content = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .build();
        let clamp = adw::Clamp::builder()
            .maximum_size(720)
            .margin_top(16)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 16);
        clamp.set_child(Some(&root));
        content.set_child(Some(&clamp));
        toolbar.set_content(Some(&content));

        // Header block
        let hbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
        hbox.set_halign(gtk::Align::Center);
        let icon = gtk::Image::from_icon_name("preferences-color-symbolic");
        icon.set_pixel_size(32);
        icon.set_halign(gtk::Align::Center);
        let title = gtk::Label::new(Some("Steel Legend RGB"));
        title.add_css_class("title-1");
        let sub = gtk::Label::new(Some("ASRock B550M Steel Legend"));
        sub.add_css_class("dim-label");
        hbox.append(&icon);
        hbox.append(&title);
        hbox.append(&sub);
        if demo {
            let dl = gtk::Label::new(Some(DEMO_BANNER));
            dl.add_css_class("accent");
            hbox.append(&dl);
        }
        root.append(&hbox);

        // Status
        let banner = adw::Banner::new("");
        banner.set_button_label(Some("再読み込み"));
        root.append(&banner);

        let status_card = adw::PreferencesGroup::new();
        let status_label = gtk::Label::new(Some("接続中"));
        status_label.set_wrap(true);
        status_label.set_xalign(0.0);
        status_label.set_selectable(true);
        status_card.add(&status_label);
        root.append(&status_card);

        // Lighting
        let lighting_group = adw::PreferencesGroup::builder()
            .title("照明をカスタマイズ")
            .build();
        let zone_row = adw::ComboRow::builder().title("照明の場所").build();
        lighting_group.add(&zone_row);
        let mode_row = adw::ComboRow::builder().title("点灯パターン").build();
        lighting_group.add(&mode_row);
        root.append(&lighting_group);

        // Color & brightness
        let color_group = adw::PreferencesGroup::builder().title("色と明るさ").build();
        let color_row = adw::ActionRow::builder().title("カラー").build();
        let color_dialog = gtk::ColorDialog::builder()
            .title("カラー")
            .modal(true)
            .with_alpha(false)
            .build();
        let color_button = gtk::ColorDialogButton::new(Some(color_dialog));
        color_button.set_valign(gtk::Align::Center);
        color_row.add_suffix(&color_button);

        let color_entry = gtk::Entry::builder()
            .max_length(7)
            .width_chars(9)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Center)
            .placeholder_text("RRGGBB")
            .build();
        color_row.add_suffix(&color_entry);
        color_group.add(&color_row);

        let preset_row = adw::ActionRow::builder().title("プリセット").build();
        let preset_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        preset_box.set_halign(gtk::Align::End);
        let presets = [
            ("白", "FFFFFF"),
            ("赤", "FF0000"),
            ("青", "0000FF"),
            ("緑", "00FF00"),
            ("紫", "8000FF"),
            ("琥珀", "FFBF00"),
        ];
        let mut preset_buttons = Vec::new();
        for (label, hexval) in presets {
            let btn = gtk::Button::with_label(label);
            btn.set_valign(gtk::Align::Center);
            preset_box.append(&btn);
            preset_buttons.push((btn, hexval));
        }
        preset_row.add_suffix(&preset_box);
        color_group.add(&preset_row);

        let brightness_row = adw::ActionRow::builder().title("明るさ").build();
        brightness_row.set_tooltip_text(Some("明るさは固定色・呼吸・点滅に適用されます。"));
        let brightness_scale =
            gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        brightness_scale.set_digits(0);
        brightness_scale.set_size_request(220, -1);
        brightness_scale.set_halign(gtk::Align::End);
        brightness_scale.set_valign(gtk::Align::Center);
        brightness_scale.set_draw_value(true);
        brightness_row.add_suffix(&brightness_scale);
        color_group.add(&brightness_row);
        root.append(&color_group);

        // Speed
        let speed_group = adw::PreferencesGroup::builder()
            .title("アニメーション")
            .build();
        let speed_row = adw::ActionRow::builder()
            .title("アニメーション速度")
            .subtitle("遅い → 速い")
            .build();
        let speed_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        speed_scale.set_digits(0);
        speed_scale.set_size_request(220, -1);
        speed_scale.set_halign(gtk::Align::End);
        speed_scale.set_valign(gtk::Align::Center);
        speed_scale.set_draw_value(true);
        speed_row.add_suffix(&speed_scale);
        speed_group.add(&speed_row);
        root.append(&speed_group);

        // Footer actions
        let footer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        footer.set_margin_start(24);
        footer.set_margin_end(24);
        footer.set_margin_top(12);
        footer.set_margin_bottom(16);
        let action_group = adw::PreferencesGroup::builder()
            .title("現在の状態")
            .build();
        let apply_button = gtk::Button::with_label("適用");
        apply_button.add_css_class("suggested-action");
        apply_button.set_hexpand(true);
        let off_button = gtk::Button::with_label("全部消灯");
        off_button.set_hexpand(true);
        let save_button = gtk::Button::with_label("本体に保存");
        save_button.set_hexpand(true);
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        button_box.set_homogeneous(true);
        button_box.append(&apply_button);
        button_box.append(&off_button);
        button_box.append(&save_button);
        let note = gtk::Label::new(Some(
            "現在の設定を電源断後も保持します。通常の適用とは別の操作です。",
        ));
        note.set_wrap(true);
        note.set_xalign(0.0);
        note.add_css_class("dim-label");
        action_group.add(&button_box);
        action_group.add(&note);
        footer.append(&action_group);
        toolbar.add_bottom_bar(&footer);
        window.set_content(Some(&toolbar));

        let lw = Rc::new(Self {
            window,
            demo,
            demo_state: RefCell::new(None),
            state: RefCell::new(None),
            busy: Cell::new(false),
            connected: Cell::new(false),
            loading: Cell::new(false),
            color_valid: Cell::new(true),
            last_error: RefCell::new(String::new()),
            current_text: RefCell::new(String::new()),
            zone_ids: RefCell::new(Vec::new()),
            mode_keys: RefCell::new(Vec::new()),
            refresh_button,
            banner,
            status_label,
            zone_row,
            mode_row,
            color_row,
            color_button,
            color_entry,
            preset_box,
            brightness_row,
            brightness_scale,
            speed_row,
            speed_scale,
            apply_button,
            off_button,
            save_button,
        });

        {
            let lw_c = Rc::clone(&lw);
            lw.window.connect_close_request(move |_| {
                if lw_c.busy.get() {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.refresh_button.connect_clicked(move |_| lw_c.refresh());
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.banner.connect_button_clicked(move |_| lw_c.refresh());
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.zone_row.connect_selected_notify(move |_| {
                if !lw_c.loading.get() {
                    lw_c.load_selection();
                    lw_c.update_sensitivity();
                    lw_c.update_status();
                }
            });
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.mode_row.connect_selected_notify(move |_| {
                if lw_c.loading.get() {
                    return;
                }
                if let Some(mode) = lw_c.selected_mode() {
                    if MODES.iter().any(|m| m.key == mode)
                        && !COLOR_MODES.contains(&mode.as_str())
                        && !lw_c.color_valid.get()
                    {
                        let sel = lw_c.selected_zone();
                        let reset_hex = lw_c.state.borrow().as_ref().and_then(|st| {
                            st.zones
                                .iter()
                                .find(|z| sel.is_none() || Some(z.index) == sel)
                                .map(|z| color_hex(z.color))
                        });
                        if let Some(hex) = reset_hex {
                            lw_c.color_entry.set_text(&hex);
                        }
                    }
                }
                lw_c.update_sensitivity();
            });
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.color_entry.connect_changed(move |entry| {
                if lw_c.loading.get() {
                    return;
                }
                let text = entry.text().to_string();
                match parse_color(&text) {
                    Ok(rgb) => {
                        lw_c.color_valid.set(true);
                        entry.remove_css_class("error");
                        if let Ok(rgba) = gtk::gdk::RGBA::parse(format!("#{}", color_hex(rgb))) {
                            lw_c.loading.set(true);
                            lw_c.color_button.set_rgba(&rgba);
                            lw_c.loading.set(false);
                        }
                    }
                    Err(_) => {
                        lw_c.color_valid.set(false);
                        entry.add_css_class("error");
                    }
                }
                lw_c.update_sensitivity();
            });
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.color_button.connect_rgba_notify(move |btn| {
                if lw_c.loading.get() {
                    return;
                }
                let rgba = btn.rgba();
                let rgb = (
                    (rgba.red() * 255.0).round() as u8,
                    (rgba.green() * 255.0).round() as u8,
                    (rgba.blue() * 255.0).round() as u8,
                );
                lw_c.color_entry.set_text(&color_hex(rgb));
                lw_c.color_entry.remove_css_class("error");
                lw_c.color_valid.set(true);
                lw_c.update_sensitivity();
            });
        }
        for (btn, hexval) in preset_buttons {
            let lw_c = Rc::clone(&lw);
            btn.connect_clicked(move |_| {
                lw_c.color_entry.set_text(hexval);
            });
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.brightness_scale.connect_value_changed(move |_| {
                if !lw_c.loading.get() {
                    lw_c.update_sensitivity();
                }
            });
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.speed_scale.connect_value_changed(move |_| {
                if !lw_c.loading.get() {
                    lw_c.update_sensitivity();
                }
            });
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.apply_button.connect_clicked(move |_| lw_c.on_apply());
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.off_button.connect_clicked(move |_| lw_c.on_off());
        }
        {
            let lw_c = Rc::clone(&lw);
            lw.save_button.connect_clicked(move |_| lw_c.on_save());
        }

        lw.update_sensitivity();
        lw.update_status();
        lw
    }

    fn selected_zone(&self) -> Option<u8> {
        let ids = self.zone_ids.borrow();
        let idx = self.zone_row.selected() as usize;
        ids.get(idx).copied().flatten()
    }

    fn selected_mode(&self) -> Option<String> {
        let keys = self.mode_keys.borrow();
        let idx = self.mode_row.selected() as usize;
        keys.get(idx).cloned().flatten()
    }

    fn update_sensitivity(&self) {
        let base = self.connected.get() && !self.busy.get();
        self.zone_row.set_sensitive(base);
        self.mode_row.set_sensitive(base);
        let mode = self.selected_mode();
        let known = mode
            .as_deref()
            .map(|m| MODES.iter().any(|d| d.key == m))
            .unwrap_or(false);
        let color_enabled = base
            && mode
                .as_deref()
                .map(|m| COLOR_MODES.contains(&m))
                .unwrap_or(false);
        self.color_row.set_sensitive(color_enabled);
        self.preset_box.set_sensitive(color_enabled);
        self.brightness_row.set_sensitive(color_enabled);
        let speed_enabled = base
            && known
            && !matches!(mode.as_deref(), Some("off" | "static" | "neon"));
        self.speed_row.set_sensitive(speed_enabled);
        self.apply_button
            .set_sensitive(base && known && self.color_valid.get());
        self.off_button.set_sensitive(base);
        self.save_button.set_sensitive(base);
        self.refresh_button.set_sensitive(!self.busy.get());
    }

    fn update_status(&self) {
        if self.busy.get() {
            self.status_label.set_text("処理中…");
            self.banner.set_revealed(false);
            return;
        }
        let err = self.last_error.borrow().clone();
        if !err.is_empty() {
            self.status_label.set_text(&err);
            self.banner.set_title("接続できません");
            self.banner.set_revealed(true);
            return;
        }
        if self.connected.get() {
            if let Some(ref st) = *self.state.borrow() {
                let mut txt = format!("接続済み（{}領域）", st.zones.len());
                let cur = self.current_text.borrow();
                if !cur.is_empty() {
                    txt.push(' ');
                    txt.push_str(&cur);
                }
                if self.demo {
                    txt = format!("{DEMO_BANNER} {txt}");
                }
                self.status_label.set_text(&txt);
                self.banner.set_revealed(false);
                return;
            }
        }
        self.status_label.set_text("未接続");
        self.banner.set_revealed(false);
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.update_sensitivity();
        self.update_status();
    }

    fn run_op<F>(self: &Rc<Self>, op: F, success_message: &'static str)
    where
        F: FnOnce() -> Result<Option<DeviceState>, String> + Send + 'static,
    {
        if self.busy.get() {
            return;
        }
        self.set_busy(true);
        let lw = Rc::clone(self);
        glib::spawn_future_local(async move {
            let res = gio::spawn_blocking(op)
                .await
                .unwrap_or_else(|_| Err("バックグラウンド処理が失敗しました".into()));
            match res {
                Ok(maybe_state) => {
                    if let Some(st) = maybe_state {
                        lw.load_state(st);
                        lw.connected.set(true);
                        lw.last_error.borrow_mut().clear();
                    }
                    lw.set_busy(false);
                    let mut txt = success_message.to_string();
                    let cur = lw.current_text.borrow();
                    if !cur.is_empty() {
                        txt.push(' ');
                        txt.push_str(&cur);
                    }
                    if lw.demo {
                        txt = format!("{DEMO_BANNER} {txt}");
                    }
                    lw.status_label.set_text(&txt);
                }
                Err(msg) => {
                    lw.connected.set(false);
                    *lw.last_error.borrow_mut() = msg;
                    lw.set_busy(false);
                }
            }
        });
    }

    fn demo_read(&self) -> DeviceState {
        let mut cell = self.demo_state.borrow_mut();
        if let Some(ref st) = *cell {
            return st.clone();
        }
        let counts = [1, 1, 80, 80, 5, 7, 8, 30];
        let swap = 0x1c;
        let zones = [0u8, 1, 2, 3, 5, 6]
            .into_iter()
            .map(|i| ZoneState {
                index: i,
                name: ZONE_NAMES[i as usize],
                led_count: counts[i as usize],
                rg_swap: (swap & (1 << i)) != 0,
                mode: if i < 2 { 0 } else { 1 },
                color: if i < 2 { (0, 0, 0) } else { (0, 128, 128) },
                speed: 128,
                sync: false,
            })
            .collect();
        let st = DeviceState {
            path: "demo".into(),
            zones,
            counts,
            mask: 0x6f,
            swap_mask: swap,
        };
        *cell = Some(st.clone());
        st
    }

    fn demo_apply(
        &self,
        zone: ZoneTarget,
        mode: &str,
        hex_text: &str,
        speed: i32,
        brightness: i32,
    ) -> Result<DeviceState, String> {
        let st = self.demo_read();
        let mut rgb = parse_color(hex_text).map_err(|e| e.to_string())?;
        let mid = MODES
            .iter()
            .find(|m| m.key == mode)
            .map(|m| m.id)
            .ok_or_else(|| "未対応のモードです".to_string())?;
        let raw = speed_to_raw(speed).map_err(|e| e.to_string())?;
        if COLOR_MODES.contains(&mode) {
            rgb = (
                (rgb.0 as f64 * brightness as f64 / 100.0).round() as u8,
                (rgb.1 as f64 * brightness as f64 / 100.0).round() as u8,
                (rgb.2 as f64 * brightness as f64 / 100.0).round() as u8,
            );
        }
        let new_zones = st
            .zones
            .iter()
            .map(|z| {
                let target_hit = match zone {
                    ZoneTarget::All => true,
                    ZoneTarget::One(idx) => z.index == idx,
                };
                if target_hit {
                    ZoneState {
                        index: z.index,
                        name: z.name,
                        led_count: z.led_count,
                        rg_swap: z.rg_swap,
                        mode: mid,
                        color: rgb,
                        speed: raw,
                        sync: false,
                    }
                } else {
                    z.clone()
                }
            })
            .collect();
        let next = DeviceState {
            path: st.path,
            zones: new_zones,
            counts: st.counts,
            mask: st.mask,
            swap_mask: st.swap_mask,
        };
        *self.demo_state.borrow_mut() = Some(next.clone());
        Ok(next)
    }

    fn refresh(self: &Rc<Self>) {
        if self.demo {
            let st = self.demo_read();
            self.run_op(move || Ok(Some(st)), "接続済み");
        } else {
            self.run_op(
                || {
                    let mut ctrl = Controller::open_default().map_err(|e| e.to_string())?;
                    ctrl.read_state().map(Some).map_err(|e| e.to_string())
                },
                "接続済み",
            );
        }
    }

    fn on_apply(self: &Rc<Self>) {
        let Some(mode) = self.selected_mode() else {
            return;
        };
        if !self.connected.get()
            || self.busy.get()
            || !MODES.iter().any(|m| m.key == mode)
            || !self.color_valid.get()
        {
            return;
        }
        let zone = match self.selected_zone() {
            None => ZoneTarget::All,
            Some(z) => ZoneTarget::One(z),
        };
        let hex_text = self.color_entry.text().to_string();
        let speed = self.speed_scale.value() as i32;
        let brightness = self.brightness_scale.value() as i32;

        if self.demo {
            let next = self.demo_apply(zone, &mode, &hex_text, speed, brightness);
            self.run_op(move || next.map(Some), "適用して読み戻しを確認しました");
        } else {
            self.run_op(
                move || {
                    let mut ctrl = Controller::open_default().map_err(|e| e.to_string())?;
                    ctrl.apply(zone, &mode, &hex_text, speed, brightness)
                        .map(Some)
                        .map_err(|e| e.to_string())
                },
                "適用して読み戻しを確認しました",
            );
        }
    }

    fn on_off(self: &Rc<Self>) {
        if !self.connected.get() || self.busy.get() {
            return;
        }
        if self.demo {
            let next = self.demo_apply(ZoneTarget::All, "off", "000000", 50, 100);
            self.run_op(move || next.map(Some), "適用して読み戻しを確認しました");
        } else {
            self.run_op(
                || {
                    let mut ctrl = Controller::open_default().map_err(|e| e.to_string())?;
                    ctrl.apply(ZoneTarget::All, "off", "000000", 50, 100)
                        .map(Some)
                        .map_err(|e| e.to_string())
                },
                "適用して読み戻しを確認しました",
            );
        }
    }

    fn on_save(self: &Rc<Self>) {
        if !self.connected.get() || self.busy.get() {
            return;
        }
        if self.demo {
            self.run_op(|| Ok(None), "デモ保存しました");
        } else {
            self.run_op(
                || {
                    let mut ctrl = Controller::open_default().map_err(|e| e.to_string())?;
                    ctrl.save().map(|_| None).map_err(|e| e.to_string())
                },
                "本体への保存コマンドを受け付けました",
            );
        }
    }

    fn load_state(&self, state: DeviceState) {
        let prev_zone = self.selected_zone();
        self.connected.set(true);
        self.loading.set(true);
        let mut zone_names = vec![ALL_LABEL.to_string()];
        let mut zone_ids = vec![None];
        for z in &state.zones {
            zone_names.push(z.name.to_string());
            zone_ids.push(Some(z.index));
        }
        let refs: Vec<&str> = zone_names.iter().map(String::as_str).collect();
        self.zone_row.set_model(Some(&gtk::StringList::new(&refs)));
        let prev_idx = zone_ids.iter().position(|&id| id == prev_zone).unwrap_or(0);
        self.zone_row.set_selected(prev_idx as u32);
        *self.zone_ids.borrow_mut() = zone_ids;
        *self.state.borrow_mut() = Some(state);
        self.loading.set(false);
        self.load_selection();
        self.update_sensitivity();
    }

    fn load_selection(&self) {
        let st_guard = self.state.borrow();
        let Some(ref st) = *st_guard else {
            return;
        };
        let sel = self.selected_zone();
        let subset: Vec<&ZoneState> = st
            .zones
            .iter()
            .filter(|z| sel.is_none() || Some(z.index) == sel)
            .collect();
        if subset.is_empty() {
            return;
        }
        let first = subset[0];
        let same = subset
            .iter()
            .all(|z| (z.mode, z.color, z.speed) == (first.mode, first.color, first.speed));
        let key = mode_key_from_id(first.mode);
        let placeholder: Option<String> = if !same {
            Some(MIXED_LABEL.to_string())
        } else if key.is_none() {
            Some(format!("{UNKNOWN_LABEL} (0x{:02X})", first.mode))
        } else {
            None
        };

        self.loading.set(true);
        let mut mkeys: Vec<Option<String>> = Vec::new();
        let mut mlabels: Vec<String> = Vec::new();
        if let Some(ref ph) = placeholder {
            mkeys.push(None);
            mlabels.push(ph.clone());
        }
        for m in MODES {
            mkeys.push(Some(m.key.to_string()));
            mlabels.push(m.label.to_string());
        }
        let mrefs: Vec<&str> = mlabels.iter().map(String::as_str).collect();
        self.mode_row.set_model(Some(&gtk::StringList::new(&mrefs)));
        let sel_idx = if placeholder.is_some() {
            0
        } else {
            let k = key.unwrap();
            MODES.iter().position(|m| m.key == k).unwrap_or(0)
        };
        self.mode_row.set_selected(sel_idx as u32);
        *self.mode_keys.borrow_mut() = mkeys;

        let hex_val = color_hex(first.color);
        self.color_entry.set_text(&hex_val);
        if let Ok(rgba) = gtk::gdk::RGBA::parse(format!("#{hex_val}")) {
            self.color_button.set_rgba(&rgba);
        }
        self.speed_scale
            .set_value(speed_percent(first.speed) as f64);
        self.brightness_scale.set_value(100.0);
        self.color_valid.set(true);
        self.color_entry.remove_css_class("error");

        let mode_label = placeholder
            .as_deref()
            .or_else(|| key.and_then(mode_label_from_key))
            .unwrap_or("unknown");
        let cur = if placeholder.as_deref() == Some(MIXED_LABEL) {
            format!("現在: {mode_label}")
        } else {
            format!("現在: {mode_label} #{hex_val}")
        };
        *self.current_text.borrow_mut() = cur;
        self.loading.set(false);
    }
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("使い方: steel-legend-rgb [--demo]");
        return glib::ExitCode::SUCCESS;
    }
    let demo = args.iter().any(|a| a == "--demo");

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::FLAGS_NONE)
        .build();

    let win_cell: Rc<RefCell<Option<Rc<LightingWindow>>>> = Rc::new(RefCell::new(None));
    app.connect_activate(move |application| {
        if let Some(display) = gtk::gdk::Display::default() {
            matugen::ensure_matugen_live_reload(&display);
        }
        if let Some(ref lw) = *win_cell.borrow() {
            lw.window.present();
            return;
        }
        let lw = LightingWindow::new(application, demo);
        lw.refresh();
        lw.window.present();
        *win_cell.borrow_mut() = Some(lw);
    });

    app.run_with_args(&["steel-legend-rgb"])
}
