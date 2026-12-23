//! イコライザウィンドウ (10 バンド EqFader + プリセット + フラット + 再生速度 + モノラル)。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::glib;

use crate::context::AppContext;
use crate::protocol::{EQ_BANDS, EQ_MAX_DB, EQ_MIN_DB};
use crate::store::{SPEED_MAX, SPEED_MIN};
use crate::widgets::{is_text_input, make_label, EqFader};

pub struct EqualizerWindow {
    pub window: adw::Window,
}

impl EqualizerWindow {
    pub fn new(ctx: AppContext, parent: Option<&adw::ApplicationWindow>) -> Self {
        let win = adw::Window::builder()
            .title("イコライザ")
            .default_width(540)
            .default_height(340)
            .resizable(false)
            .build();
        win.add_css_class("music");
        win.add_css_class("music-eq");
        if let Some(p) = parent {
            win.set_transient_for(Some(p));
        }

        let view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.set_show_title(true);
        view.add_top_bar(&header);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 14);
        body.set_margin_start(20);
        body.set_margin_end(20);
        body.set_margin_top(10);
        body.set_margin_bottom(18);
        view.set_content(Some(&body));
        win.set_content(Some(&view));

        // プリセット行
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let preset_lbl = make_label("プリセット", &["music-eq-label"], 0.0, false);
        top.append(&preset_lbl);

        let mut presets = ctx.store().eq_presets();
        if presets.is_empty() {
            presets = vec![
                "Flat".to_string(),
                "Rock".to_string(),
                "Pop".to_string(),
                "Jazz".to_string(),
                "Classical".to_string(),
                "Electronic".to_string(),
                "Bass Boost".to_string(),
                "Vocal".to_string(),
                "Custom".to_string(),
            ];
        } else if !presets.iter().any(|p| p == "Custom") {
            presets.push("Custom".to_string());
        }
        let preset_refs: Vec<&str> = presets.iter().map(String::as_str).collect();
        let preset_dd = gtk::DropDown::from_strings(&preset_refs);
        preset_dd.add_css_class("music-eq-preset");
        preset_dd.set_hexpand(true);
        top.append(&preset_dd);

        let flat_btn = gtk::Button::with_label("フラット");
        flat_btn.add_css_class("music-eq-flat");
        top.append(&flat_btn);
        body.append(&top);

        // 10 バンドフェーダー
        let bands_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bands_row.set_homogeneous(true);
        bands_row.set_vexpand(true);

        let syncing = Rc::new(Cell::new(false));
        let mut faders: Vec<(EqFader, gtk::Label)> = Vec::new();
        for (idx, &band_name) in EQ_BANDS.iter().enumerate() {
            let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
            col.set_halign(gtk::Align::Center);

            let db_lbl = make_label("0", &["music-eq-db", "music-numeric"], 0.5, false);
            col.append(&db_lbl);

            let fader = EqFader::new(idx, band_name);
            fader.set_size_request(-1, 150);
            fader.set_vexpand(true);
            {
                let st = ctx.store();
                let sync_c = Rc::clone(&syncing);
                let db_c = db_lbl.clone();
                fader.connect_value_changed(move |f| {
                    let v = f.value().clamp(EQ_MIN_DB, EQ_MAX_DB);
                    db_c.set_text(&format!("{v:+.0}"));
                    if !sync_c.get() {
                        st.set_eq_band(idx, v);
                    }
                });
            }
            col.append(&fader);

            let freq_lbl = make_label(band_name, &["music-eq-freq"], 0.5, false);
            col.append(&freq_lbl);
            bands_row.append(&col);
            faders.push((fader, db_lbl));
        }
        body.append(&bands_row);

        // 再生速度
        let speed_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        speed_row.append(&make_label("再生速度", &["music-eq-label"], 0.0, false));
        let speed_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, SPEED_MIN, SPEED_MAX, 0.05);
        speed_scale.set_draw_value(false);
        speed_scale.set_hexpand(true);
        speed_row.append(&speed_scale);
        let speed_val = make_label("1.00×", &["music-eq-db", "music-numeric"], 1.0, false);
        speed_val.set_width_chars(6);
        speed_row.append(&speed_val);
        body.append(&speed_row);

        // モノラル
        let mono_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let mono_lbl = make_label("モノラル再生", &["music-eq-label"], 0.0, false);
        mono_lbl.set_hexpand(true);
        mono_row.append(&mono_lbl);
        let mono_sw = gtk::Switch::new();
        mono_sw.set_valign(gtk::Align::Center);
        mono_row.append(&mono_sw);
        body.append(&mono_row);

        // イベント接続
        let presets_rc = Rc::new(presets);
        {
            let st = ctx.store();
            let sync_c = Rc::clone(&syncing);
            let pr = Rc::clone(&presets_rc);
            preset_dd.connect_selected_notify(move |dd| {
                if sync_c.get() {
                    return;
                }
                if let Some(name) = pr.get(dd.selected() as usize) {
                    if name != "Custom" {
                        st.set_eq_preset(name);
                    }
                }
            });
        }
        {
            let st = ctx.store();
            flat_btn.connect_clicked(move |_| st.set_eq_preset("Flat"));
        }
        {
            let st = ctx.store();
            let sync_c = Rc::clone(&syncing);
            let sv = speed_val.clone();
            speed_scale.connect_value_changed(move |sc| {
                let v = sc.value();
                sv.set_text(&format!("{v:.2}×"));
                if !sync_c.get() {
                    st.set_speed(v);
                }
            });
        }
        {
            let c = ctx.client();
            let sync_c = Rc::clone(&syncing);
            mono_sw.connect_state_set(move |_, on| {
                if !sync_c.get() {
                    let mut fields = serde_json::Map::new();
                    fields.insert(
                        "name".to_string(),
                        serde_json::Value::String(if on { "on" } else { "off" }.to_string()),
                    );
                    c.request("mono", fields, None, None, None);
                }
                glib::Propagation::Proceed
            });
        }

        // Space で再生/一時停止
        {
            let st = ctx.store();
            let win_w = win.downgrade();
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, keyval, _, state| {
                if keyval == gdk::Key::space && state.is_empty() {
                    if let Some(w) = win_w.upgrade() {
                        if !is_text_input(gtk::prelude::GtkWindowExt::focus(&w)) {
                            st.toggle();
                            return glib::Propagation::Stop;
                        }
                    }
                }
                glib::Propagation::Proceed
            });
            win.add_controller(keys);
        }

        // 状態同期
        let faders_rc = Rc::new(RefCell::new(faders));
        let sync_ui = {
            let ctx = ctx.clone();
            let syncing = Rc::clone(&syncing);
            let faders_rc = Rc::clone(&faders_rc);
            let preset_dd = preset_dd.clone();
            let presets_rc = Rc::clone(&presets_rc);
            let speed_scale = speed_scale.clone();
            let speed_val = speed_val.clone();
            let mono_sw = mono_sw.clone();
            move || {
                let st = ctx.store().status();
                syncing.set(true);
                for (i, (fader, lbl)) in faders_rc.borrow().iter().enumerate() {
                    let v = st.eq.get(i).copied().unwrap_or(0.0);
                    fader.set_value(v);
                    lbl.set_text(&format!("{v:+.0}"));
                }
                if let Some(pos) = presets_rc.iter().position(|p| p == &st.eq_preset) {
                    preset_dd.set_selected(pos as u32);
                }
                speed_scale.set_value(st.speed);
                speed_val.set_text(&format!("{:.2}×", st.speed));
                mono_sw.set_active(st.mono);
                syncing.set(false);
            }
        };
        let s1 = sync_ui.clone();
        ctx.store().connect_status_changed(move || s1());
        sync_ui();

        Self { window: win }
    }
}
