//! Mouse peripheral settings (`org.gnome.desktop.peripherals.mouse`)
//! and Ringo mouse stroke / trigger+wheel gesture configuration (`~/.config/ringo/gestures.json`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use ringo_common::gestures::{
    format_stroke_arrows, normalize_stroke_pattern, GestureBinding, GesturesConfig,
    MouseTriggerButton, MouseTriggerModifier, BUILTIN_MOUSE_GESTURES, DEFAULT_MOUSE_THRESHOLD_PX,
    MAX_MOUSE_THRESHOLD_PX, MAX_STROKE_LEN, MIN_MOUSE_THRESHOLD_PX,
};

use crate::gestures_ui::{
    build_gesture_action_row, build_gsettings_int, build_gsettings_range, build_gsettings_switch,
    save_gestures_or_show_error, BindingPicker, StrokePad,
};
use crate::helpers;

const MOUSE_SCHEMA: &str = "org.gnome.desktop.peripherals.mouse";

fn open_mouse_gesture_dialog<F>(
    anchor: &gtk::Widget,
    title: &str,
    existing_id: Option<String>,
    init_pattern: &str,
    init_binding: GestureBinding,
    cfg_ref: &Rc<RefCell<GesturesConfig>>,
    on_done: F,
) where
    F: Fn(String, GestureBinding, Option<String>) + 'static,
{
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(480)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(14);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);

    let pattern_state = Rc::new(RefCell::new(
        normalize_stroke_pattern(init_pattern).unwrap_or_default(),
    ));
    let binding_state = Rc::new(RefCell::new(init_binding.canonicalized()));
    let conflict_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let threshold = cfg_ref.borrow().mouse.clamped_threshold_px();

    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let pat_title = gtk::Label::new(Some("ストローク:"));
    pat_title.add_css_class("dimmed");
    let pat_badge = gtk::Label::new(Some(&format_stroke_arrows(&pattern_state.borrow())));
    pat_badge.add_css_class("gesture-stroke-badge");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let conflict_lbl = gtk::Label::new(None);
    conflict_lbl.add_css_class("caption");
    conflict_lbl.add_css_class("error");
    conflict_lbl.set_visible(false);
    status_row.append(&pat_title);
    status_row.append(&pat_badge);
    status_row.append(&spacer);
    status_row.append(&conflict_lbl);
    body.append(&status_row);

    let save_btn = gtk::Button::with_label("保存");
    save_btn.add_css_class("suggested-action");

    let refresh_status = {
        let pat_s = Rc::clone(&pattern_state);
        let bind_s = Rc::clone(&binding_state);
        let conf_s = Rc::clone(&conflict_id);
        let cfg_s = Rc::clone(cfg_ref);
        let ig_s = existing_id.clone();
        let badge_w = pat_badge.clone();
        let conf_w = conflict_lbl.clone();
        let save_w = save_btn.clone();
        Rc::new(move || {
            let pat = pat_s.borrow().clone();
            let b_none = bind_s.borrow().is_none();
            badge_w.set_label(&format_stroke_arrows(&pat));
            if pat.is_empty() {
                conf_w.set_text("1〜4 方向のストロークを入力してください");
                conf_w.set_visible(true);
                *conf_s.borrow_mut() = None;
                save_w.set_sensitive(false);
                return;
            }
            let conflict = cfg_s
                .borrow()
                .mouse
                .find_stroke_conflict(&pat, ig_s.as_deref());
            if let Some((cid, clabel)) = conflict {
                conf_w.set_text(&format!("「{clabel}」と重複（保存すると置き換え）"));
                conf_w.set_visible(true);
                *conf_s.borrow_mut() = Some(cid);
            } else {
                conf_w.set_visible(false);
                *conf_s.borrow_mut() = None;
            }
            save_w.set_sensitive(!b_none);
        })
    };

    let pad = {
        let pat_u = Rc::clone(&pattern_state);
        let ref_u = Rc::clone(&refresh_status);
        let pat_e = Rc::clone(&pattern_state);
        let ref_e = Rc::clone(&refresh_status);
        StrokePad::new(
            threshold,
            move |pat, _arrows, active| {
                if active && !pat.is_empty() {
                    *pat_u.borrow_mut() = pat;
                    ref_u();
                }
            },
            move |pat, _arrows, active| {
                if active && !pat.is_empty() {
                    *pat_e.borrow_mut() = pat;
                    ref_e();
                }
            },
        )
    };
    body.append(&pad.frame);

    // Direction buttons row: ← → ↑ ↓  |  1歩戻す  クリア
    let dir_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    for &(code, arrow) in &[('L', "←"), ('R', "→"), ('U', "↑"), ('D', "↓")] {
        let btn = gtk::Button::with_label(arrow);
        btn.add_css_class("gesture-dir-btn");
        let pat_d = Rc::clone(&pattern_state);
        let ref_d = Rc::clone(&refresh_status);
        btn.connect_clicked(move |_| {
            let mut changed = false;
            {
                let mut cur = pat_d.borrow_mut();
                if cur.len() < MAX_STROKE_LEN && cur.chars().last() != Some(code) {
                    cur.push(code);
                    changed = true;
                }
            }
            if changed {
                ref_d();
            }
        });
        dir_bar.append(&btn);
    }

    let dir_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dir_spacer.set_hexpand(true);
    dir_bar.append(&dir_spacer);

    let undo_btn = gtk::Button::with_label("1歩戻す");
    undo_btn.add_css_class("flat");
    {
        let pat_u = Rc::clone(&pattern_state);
        let ref_u = Rc::clone(&refresh_status);
        undo_btn.connect_clicked(move |_| {
            {
                let mut cur = pat_u.borrow_mut();
                cur.pop();
            }
            ref_u();
        });
    }
    let clear_btn = gtk::Button::with_label("クリア");
    clear_btn.add_css_class("flat");
    {
        let pat_c = Rc::clone(&pattern_state);
        let ref_c = Rc::clone(&refresh_status);
        let pad_area = pad.area.clone();
        let _ = pad_area;
        let pad_rc = Rc::new(pad);
        clear_btn.connect_clicked(move |_| {
            pat_c.borrow_mut().clear();
            pad_rc.clear();
            ref_c();
        });
        dir_bar.append(&undo_btn);
        dir_bar.append(&clear_btn);
    }
    body.append(&dir_bar);

    // Action picker
    let action_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let action_lbl = gtk::Label::new(Some("実行する操作"));
    action_lbl.set_xalign(0.0);
    action_lbl.set_hexpand(true);
    action_box.append(&action_lbl);

    let picker = {
        let bind_c = Rc::clone(&binding_state);
        let ref_c = Rc::clone(&refresh_status);
        BindingPicker::new(init_binding, move |next| {
            *bind_c.borrow_mut() = next;
            ref_c();
        })
    };
    action_box.append(&picker.container);
    body.append(&action_box);

    refresh_status();

    let btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btns.set_halign(gtk::Align::End);
    btns.set_margin_top(4);
    let cancel_btn = gtk::Button::with_label("キャンセル");
    btns.append(&cancel_btn);
    btns.append(&save_btn);
    body.append(&btns);

    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    {
        let dlg = dialog.clone();
        cancel_btn.connect_clicked(move |_| {
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let pat_s = Rc::clone(&pattern_state);
        let bind_s = Rc::clone(&binding_state);
        let conf_s = Rc::clone(&conflict_id);
        let cb = Rc::new(on_done);
        save_btn.connect_clicked(move |_| {
            let Some(pat) = normalize_stroke_pattern(&pat_s.borrow()) else {
                return;
            };
            let bind = bind_s.borrow().canonicalized();
            if bind.is_none() {
                return;
            }
            let conflict = conf_s.borrow().clone();
            cb(pat, bind, conflict);
            dlg.close();
        });
    }

    dialog.present(Some(anchor));
}

fn open_mouse_gesture_test_dialog(anchor: &gtk::Widget, cfg_ref: &Rc<RefCell<GesturesConfig>>) {
    let dialog = adw::Dialog::builder()
        .title("マウスジェスチャーをテスト")
        .content_width(440)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(14);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);

    let threshold = cfg_ref.borrow().mouse.clamped_threshold_px();

    let info_lbl = gtk::Label::new(Some(
        "下のパッドを左ドラッグすると、現在の設定で認識されるストロークと操作を確認できます。",
    ));
    info_lbl.set_wrap(true);
    info_lbl.set_xalign(0.0);
    info_lbl.add_css_class("caption");
    info_lbl.add_css_class("dimmed");
    body.append(&info_lbl);

    let result_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let stroke_badge = gtk::Label::new(Some("—"));
    stroke_badge.add_css_class("gesture-stroke-badge");
    let match_lbl = gtk::Label::new(Some("ドラッグ待ち…"));
    match_lbl.set_xalign(0.0);
    match_lbl.set_hexpand(true);
    match_lbl.set_ellipsize(pango::EllipsizeMode::End);
    result_box.append(&stroke_badge);
    result_box.append(&match_lbl);
    body.append(&result_box);

    let update_readout = {
        let cfg_r = Rc::clone(cfg_ref);
        let badge_w = stroke_badge.clone();
        let match_w = match_lbl.clone();
        Rc::new(move |pat: String, arrows: String, active: bool, finished: bool| {
            if !active || pat.is_empty() {
                badge_w.set_label("—");
                match_w.set_text(if finished {
                    "デッドゾーン内（通常のクリックとして処理されます）"
                } else {
                    "ドラッグ待ち…"
                });
                return;
            }
            badge_w.set_label(&arrows);
            let matched = cfg_r.borrow().mouse.match_stroke(&pat);
            if let Some(b) = matched {
                let prefix = if finished { "実行: " } else { "候補: " };
                match_w.set_text(&format!("{prefix}{}", b.display_label()));
            } else {
                match_w.set_text("このストロークには操作が割り当てられていません");
            }
        })
    };

    let pad = {
        let u1 = Rc::clone(&update_readout);
        let u2 = Rc::clone(&update_readout);
        StrokePad::new(
            threshold,
            move |pat, arrows, active| u1(pat, arrows, active, false),
            move |pat, arrows, active| u2(pat, arrows, active, true),
        )
    };
    body.append(&pad.frame);

    let btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btns.set_halign(gtk::Align::End);
    let close_btn = gtk::Button::with_label("閉じる");
    close_btn.add_css_class("suggested-action");
    btns.append(&close_btn);
    body.append(&btns);

    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let dlg_c = dialog.clone();
    close_btn.connect_clicked(move |_| {
        dlg_c.close();
    });

    dialog.present(Some(anchor));
}

pub fn build_mouse_page() -> gtk::Box {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page = adw::PreferencesPage::new();

    if let Some(settings) = helpers::try_settings(MOUSE_SCHEMA) {
        let pointer_group = adw::PreferencesGroup::builder()
            .title("ポインタ")
            .description("Ringo コンポジタ (libinput) へ即時反映されます")
            .build();
        pointer_group.add(&build_gsettings_range(
            &settings,
            "speed",
            "速さ",
            None,
            -1.0,
            1.0,
            0.05,
            2,
        ));
        pointer_group.add(&build_gsettings_switch(
            &settings,
            "natural-scroll",
            "ナチュラルスクロール",
            Some("macOS と同じ向き"),
        ));
        pointer_group.add(&build_gsettings_switch(
            &settings,
            "left-handed",
            "左右のボタンを入れ替える",
            None,
        ));
        page.add(&pointer_group);

        let click_group = adw::PreferencesGroup::builder().title("クリック").build();
        click_group.add(&build_gsettings_int(
            &settings,
            "double-click",
            "ダブルクリックの間隔",
            Some("ミリ秒"),
            100.0,
            1000.0,
            50.0,
        ));
        click_group.add(&build_gsettings_switch(
            &settings,
            "middle-click-emulation",
            "左右同時押しで中クリック",
            None,
        ));
        page.add(&click_group);
    }

    // --- Mouse Gestures (gestures.json) ---
    let cfg = Rc::new(RefCell::new(GesturesConfig::load()));
    let suppress_ui = Rc::new(Cell::new(false));

    let mg_group = adw::PreferencesGroup::builder()
        .title("マウスジェスチャー")
        .description("トリガーボタンを押しながらマウスを動かして離すと操作を実行します（動かさずに離すと通常のクリックになります）")
        .build();

    let enabled_row = adw::SwitchRow::builder()
        .title("マウスジェスチャーを有効にする")
        .subtitle("Super + 右ドラッグによるウィンドウリサイズは常に保護されます")
        .active(cfg.borrow().mouse.enabled)
        .build();
    mg_group.add(&enabled_row);

    let trigger_labels: Vec<&str> = MouseTriggerButton::ALL
        .iter()
        .map(|b| b.label())
        .collect();
    let trigger_row = adw::ComboRow::builder().title("トリガーボタン").build();
    trigger_row.set_model(Some(&gtk::StringList::new(&trigger_labels)));
    if let Some(pos) = MouseTriggerButton::ALL
        .iter()
        .position(|&b| b == cfg.borrow().mouse.trigger_button)
    {
        trigger_row.set_selected(pos as u32);
    }
    mg_group.add(&trigger_row);

    let mod_labels: Vec<&str> = MouseTriggerModifier::ALL
        .iter()
        .map(|m| m.label())
        .collect();
    let mod_row = adw::ComboRow::builder()
        .title("修飾キー条件")
        .subtitle("ドラッグ操作が多い場合は Super や Alt との併用も選べます")
        .build();
    mod_row.set_model(Some(&gtk::StringList::new(&mod_labels)));
    if let Some(pos) = MouseTriggerModifier::ALL
        .iter()
        .position(|&m| m == cfg.borrow().mouse.trigger_modifier)
    {
        mod_row.set_selected(pos as u32);
    }
    mg_group.add(&mod_row);

    let thresh_row = adw::ActionRow::builder()
        .title("ストローク認識距離 (px)")
        .subtitle("この距離を動くごとに方向を 1 ステップ認識します")
        .build();
    let thresh_scale = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        MIN_MOUSE_THRESHOLD_PX,
        MAX_MOUSE_THRESHOLD_PX,
        4.0,
    );
    helpers::disable_scale_scroll(&thresh_scale);
    thresh_scale.set_draw_value(false);
    thresh_scale.set_digits(0);
    thresh_scale.set_size_request(132, -1);
    thresh_scale.set_valign(gtk::Align::Center);
    thresh_scale.add_css_class("settings-range-scale");
    let thresh_spin =
        gtk::SpinButton::with_range(MIN_MOUSE_THRESHOLD_PX, MAX_MOUSE_THRESHOLD_PX, 4.0);
    thresh_spin.set_digits(0);
    thresh_spin.set_numeric(true);
    thresh_spin.set_width_chars(4);
    thresh_spin.set_max_width_chars(5);
    thresh_spin.set_valign(gtk::Align::Center);
    thresh_spin.add_css_class("settings-range-spin");
    thresh_scale
        .adjustment()
        .bind_property("value", &thresh_spin.adjustment(), "value")
        .bidirectional()
        .build();
    thresh_scale.set_value(cfg.borrow().mouse.clamped_threshold_px());
    let thresh_ctrls = app_common::make_box(false, 8, "settings-range-controls");
    thresh_ctrls.set_valign(gtk::Align::Center);
    thresh_ctrls.append(&thresh_scale);
    thresh_ctrls.append(&thresh_spin);
    thresh_row.add_suffix(&thresh_ctrls);
    mg_group.add(&thresh_row);

    let trail_row = adw::SwitchRow::builder()
        .title("画面上に軌跡と操作ガイドを表示")
        .active(cfg.borrow().mouse.show_trail)
        .build();
    mg_group.add(&trail_row);

    let osd_row = adw::SwitchRow::builder()
        .title("ジェスチャー発動時に OSD を表示")
        .active(cfg.borrow().mouse.show_osd)
        .build();
    mg_group.add(&osd_row);

    page.add(&mg_group);

    // --- Trigger + Wheel ---
    let wheel_group = adw::PreferencesGroup::builder()
        .title("トリガー ＋ ホイール")
        .description("トリガーボタンを押したままホイールを回したときの操作（割り当てありで有効）")
        .build();
    let wheel_list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    wheel_group.add(&wheel_list);
    page.add(&wheel_group);

    // --- Mouse Gestures Table ---
    let bindings_group = adw::PreferencesGroup::builder()
        .title("マウスジェスチャー割り当て")
        .description("最大 4 方向のストローク（← → ↑ ↓）に操作を割り当てます")
        .build();

    let header_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    header_actions.set_valign(gtk::Align::Center);
    let add_btn = gtk::Button::with_label("カスタムを追加");
    add_btn.set_icon_name("list-add-symbolic");
    let test_btn = gtk::Button::with_label("ジェスチャーをテスト");
    let reset_all_btn = gtk::Button::with_label("初期値に戻す");
    reset_all_btn.add_css_class("destructive-action");
    header_actions.append(&add_btn);
    header_actions.append(&test_btn);
    header_actions.append(&reset_all_btn);

    let controls_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls_box.set_halign(gtk::Align::End);
    controls_box.set_margin_bottom(8);
    controls_box.append(&header_actions);
    bindings_group.add(&controls_box);

    let bindings_container = gtk::Box::new(gtk::Orientation::Vertical, 14);
    bindings_group.add(&bindings_container);
    page.add(&bindings_group);

    let sync_sensitivity = {
        let tr = trigger_row.clone();
        let mr = mod_row.clone();
        let thr = thresh_row.clone();
        let trl = trail_row.clone();
        let osd = osd_row.clone();
        let wg = wheel_group.clone();
        let bc = bindings_container.clone();
        let add_b = add_btn.clone();
        let rst_b = reset_all_btn.clone();
        move |enabled: bool| {
            tr.set_sensitive(enabled);
            mr.set_sensitive(enabled);
            thr.set_sensitive(enabled);
            trl.set_sensitive(enabled);
            osd.set_sensitive(enabled);
            wg.set_sensitive(enabled);
            bc.set_sensitive(enabled);
            add_b.set_sensitive(enabled);
            rst_b.set_sensitive(enabled);
        }
    };
    sync_sensitivity(cfg.borrow().mouse.enabled);

    type RebuildFn = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let rebuild_slot: RebuildFn = Rc::new(RefCell::new(None));

    let rebuild: Rc<dyn Fn()> = {
        let cfg_r = Rc::clone(&cfg);
        let sup_r = Rc::clone(&suppress_ui);
        let slot_r = Rc::clone(&rebuild_slot);
        let anc_r = outer.clone();
        let wl_box = wheel_list.clone();
        let bd_box = bindings_container.clone();
        let en_w = enabled_row.clone();
        let trig_w = trigger_row.clone();
        let mod_w = mod_row.clone();
        let thr_w = thresh_scale.clone();
        let trl_w = trail_row.clone();
        let osd_w = osd_row.clone();
        let sens_fn = sync_sensitivity.clone();

        Rc::new(move || {
            let snap = {
                let mut c = cfg_r.borrow_mut();
                *c = GesturesConfig::load();
                c.clone()
            };

            sup_r.set(true);
            en_w.set_active(snap.mouse.enabled);
            if let Some(pos) = MouseTriggerButton::ALL
                .iter()
                .position(|&b| b == snap.mouse.trigger_button)
            {
                trig_w.set_selected(pos as u32);
            }
            if let Some(pos) = MouseTriggerModifier::ALL
                .iter()
                .position(|&m| m == snap.mouse.trigger_modifier)
            {
                mod_w.set_selected(pos as u32);
            }
            thr_w.set_value(snap.mouse.clamped_threshold_px());
            trl_w.set_active(snap.mouse.show_trail);
            osd_w.set_active(snap.mouse.show_osd);
            sup_r.set(false);
            sens_fn(snap.mouse.enabled);

            app_common::clear_box(&wl_box);
            app_common::clear_box(&bd_box);

            // Wheel rows
            let wheel_lb = gtk::ListBox::new();
            wheel_lb.set_selection_mode(gtk::SelectionMode::None);
            wheel_lb.add_css_class("boxed-list");
            for &(is_up, title, cur_bind) in &[
                (true, "上へスクロール", &snap.mouse.wheel_up),
                (false, "下へスクロール", &snap.mouse.wheel_down),
            ] {
                let cfg_w = Rc::clone(&cfg_r);
                let slot_w = Rc::clone(&slot_r);
                let anc_w = anc_r.clone();
                let cfg_rst = Rc::clone(&cfg_r);
                let slot_rst = Rc::clone(&slot_r);
                let anc_rst = anc_r.clone();
                let modified = !cur_bind.is_none();
                let row = build_gesture_action_row(
                    title,
                    Some("トリガー押下中のみ動作"),
                    cur_bind.clone(),
                    modified,
                    move |next| {
                        {
                            let mut c = cfg_w.borrow_mut();
                            *c = GesturesConfig::load();
                            if is_up {
                                c.mouse.wheel_up = next;
                            } else {
                                c.mouse.wheel_down = next;
                            }
                            save_gestures_or_show_error(anc_w.upcast_ref(), &c);
                        }
                        if let Some(f) = slot_w.borrow().as_ref().cloned() {
                            f();
                        }
                    },
                    Some(move || {
                        {
                            let mut c = cfg_rst.borrow_mut();
                            *c = GesturesConfig::load();
                            if is_up {
                                c.mouse.wheel_up = GestureBinding::none();
                            } else {
                                c.mouse.wheel_down = GestureBinding::none();
                            }
                            save_gestures_or_show_error(anc_rst.upcast_ref(), &c);
                        }
                        if let Some(f) = slot_rst.borrow().as_ref().cloned() {
                            f();
                        }
                    }),
                );
                wheel_lb.append(&row);
            }
            wl_box.append(&wheel_lb);

            // Builtin presets list
            let preset_lb = gtk::ListBox::new();
            preset_lb.set_selection_mode(gtk::SelectionMode::None);
            preset_lb.add_css_class("boxed-list");

            for preset in BUILTIN_MOUSE_GESTURES {
                let pat = preset.pattern;
                let arrows = format_stroke_arrows(pat);
                let cur_bind = snap.mouse.effective_preset(pat);
                let modified = snap.mouse.is_preset_modified(pat);
                let has_custom_override = snap.mouse.custom.iter().any(|c| c.pattern == pat);

                let row = adw::ActionRow::builder().build();
                let badge = gtk::Label::new(Some(&arrows));
                badge.add_css_class("gesture-stroke-badge");
                badge.set_valign(gtk::Align::Center);
                row.add_prefix(&badge);

                let title_lbl = if has_custom_override {
                    format!("{pat}（カスタムで上書き中）")
                } else {
                    format!("ジェスチャー {pat}")
                };
                row.set_title(&title_lbl);
                if cur_bind.is_custom() {
                    if let Some(cmd) = &cur_bind.command {
                        row.set_subtitle(&format!("コマンド: {cmd}"));
                    }
                }

                let cfg_p = Rc::clone(&cfg_r);
                let slot_p = Rc::clone(&slot_r);
                let anc_p = anc_r.clone();
                let picker = crate::gestures_ui::BindingPicker::new(cur_bind, move |next| {
                    {
                        let mut c = cfg_p.borrow_mut();
                        *c = GesturesConfig::load();
                        c.mouse.set_preset(pat, next);
                        save_gestures_or_show_error(anc_p.upcast_ref(), &c);
                    }
                    if let Some(f) = slot_p.borrow().as_ref().cloned() {
                        f();
                    }
                });
                row.add_suffix(&picker.container);

                if modified {
                    let reset_btn = gtk::Button::from_icon_name("edit-undo-symbolic");
                    reset_btn.set_valign(gtk::Align::Center);
                    reset_btn.set_tooltip_text(Some("初期値に戻す"));
                    reset_btn.add_css_class("flat");
                    let cfg_rst = Rc::clone(&cfg_r);
                    let slot_rst = Rc::clone(&slot_r);
                    let anc_rst = anc_r.clone();
                    reset_btn.connect_clicked(move |_| {
                        {
                            let mut c = cfg_rst.borrow_mut();
                            *c = GesturesConfig::load();
                            c.mouse.reset_preset(pat);
                            save_gestures_or_show_error(anc_rst.upcast_ref(), &c);
                        }
                        if let Some(f) = slot_rst.borrow().as_ref().cloned() {
                            f();
                        }
                    });
                    row.add_suffix(&reset_btn);
                }

                preset_lb.append(&row);
            }
            bd_box.append(&preset_lb);

            // Custom gestures list
            if !snap.mouse.custom.is_empty() {
                let custom_hdr = gtk::Label::new(Some("カスタムマウスジェスチャー"));
                custom_hdr.set_xalign(0.0);
                custom_hdr.add_css_class("heading");
                custom_hdr.set_margin_top(6);
                bd_box.append(&custom_hdr);

                let custom_lb = gtk::ListBox::new();
                custom_lb.set_selection_mode(gtk::SelectionMode::None);
                custom_lb.add_css_class("boxed-list");

                for item in &snap.mouse.custom {
                    let arrows = format_stroke_arrows(&item.pattern);
                    let row = adw::ActionRow::builder()
                        .title(&format!("カスタム {}", item.pattern))
                        .subtitle(&item.binding.display_label())
                        .build();

                    let badge = gtk::Label::new(Some(&arrows));
                    badge.add_css_class("gesture-stroke-badge");
                    badge.set_valign(gtk::Align::Center);
                    row.add_prefix(&badge);

                    let edit_btn = gtk::Button::from_icon_name("document-edit-symbolic");
                    edit_btn.set_valign(gtk::Align::Center);
                    edit_btn.set_tooltip_text(Some("ジェスチャーを編集"));
                    edit_btn.add_css_class("flat");
                    {
                        let item_c = item.clone();
                        let cfg_e = Rc::clone(&cfg_r);
                        let slot_e = Rc::clone(&slot_r);
                        let anc_e = anc_r.clone();
                        edit_btn.connect_clicked(move |btn| {
                            let id_cb = item_c.id.clone();
                            let cfg_cb = Rc::clone(&cfg_e);
                            let slot_cb = Rc::clone(&slot_e);
                            let anc_cb = anc_e.clone();
                            open_mouse_gesture_dialog(
                                btn.upcast_ref(),
                                "カスタムマウスジェスチャーを編集",
                                Some(item_c.id.clone()),
                                &item_c.pattern,
                                item_c.binding.clone(),
                                &cfg_e,
                                move |pat, bind, conflict| {
                                    {
                                        let mut c = cfg_cb.borrow_mut();
                                        *c = GesturesConfig::load();
                                        if let Some(cid) = conflict {
                                            c.mouse.clear_conflict_by_id(&cid);
                                        }
                                        c.mouse.update_custom(&id_cb, &pat, bind);
                                        save_gestures_or_show_error(anc_cb.upcast_ref(), &c);
                                    }
                                    if let Some(f) = slot_cb.borrow().as_ref().cloned() {
                                        f();
                                    }
                                },
                            );
                        });
                    }
                    row.add_suffix(&edit_btn);

                    let del_btn = gtk::Button::from_icon_name("user-trash-symbolic");
                    del_btn.set_valign(gtk::Align::Center);
                    del_btn.set_tooltip_text(Some("削除"));
                    del_btn.add_css_class("flat");
                    {
                        let id = item.id.clone();
                        let cfg_d = Rc::clone(&cfg_r);
                        let slot_d = Rc::clone(&slot_r);
                        let anc_d = anc_r.clone();
                        del_btn.connect_clicked(move |_| {
                            {
                                let mut c = cfg_d.borrow_mut();
                                *c = GesturesConfig::load();
                                c.mouse.remove_custom(&id);
                                save_gestures_or_show_error(anc_d.upcast_ref(), &c);
                            }
                            if let Some(f) = slot_d.borrow().as_ref().cloned() {
                                f();
                            }
                        });
                    }
                    row.add_suffix(&del_btn);

                    custom_lb.append(&row);
                }
                bd_box.append(&custom_lb);
            }
        })
    };

    *rebuild_slot.borrow_mut() = Some(Rc::clone(&rebuild));
    rebuild();

    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        let sens_fn = sync_sensitivity.clone();
        enabled_row.connect_active_notify(move |sw| {
            if sup_w.get() {
                return;
            }
            let active = sw.is_active();
            {
                let mut c = cfg_w.borrow_mut();
                *c = GesturesConfig::load();
                c.mouse.enabled = active;
                save_gestures_or_show_error(anc_w.upcast_ref(), &c);
            }
            sens_fn(active);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        trigger_row.connect_selected_notify(move |dd| {
            if sup_w.get() {
                return;
            }
            if let Some(&btn) = MouseTriggerButton::ALL.get(dd.selected() as usize) {
                let mut c = cfg_w.borrow_mut();
                *c = GesturesConfig::load();
                c.mouse.trigger_button = btn;
                save_gestures_or_show_error(anc_w.upcast_ref(), &c);
            }
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        mod_row.connect_selected_notify(move |dd| {
            if sup_w.get() {
                return;
            }
            if let Some(&m) = MouseTriggerModifier::ALL.get(dd.selected() as usize) {
                let mut c = cfg_w.borrow_mut();
                *c = GesturesConfig::load();
                c.mouse.trigger_modifier = m;
                save_gestures_or_show_error(anc_w.upcast_ref(), &c);
            }
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        thresh_scale.adjustment().connect_value_changed(move |adj| {
            if sup_w.get() {
                return;
            }
            let val = adj
                .value()
                .clamp(MIN_MOUSE_THRESHOLD_PX, MAX_MOUSE_THRESHOLD_PX)
                .round();
            let mut c = cfg_w.borrow_mut();
            *c = GesturesConfig::load();
            c.mouse.threshold_px = val;
            save_gestures_or_show_error(anc_w.upcast_ref(), &c);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        trail_row.connect_active_notify(move |sw| {
            if sup_w.get() {
                return;
            }
            let active = sw.is_active();
            let mut c = cfg_w.borrow_mut();
            *c = GesturesConfig::load();
            c.mouse.show_trail = active;
            save_gestures_or_show_error(anc_w.upcast_ref(), &c);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        osd_row.connect_active_notify(move |sw| {
            if sup_w.get() {
                return;
            }
            let active = sw.is_active();
            let mut c = cfg_w.borrow_mut();
            *c = GesturesConfig::load();
            c.mouse.show_osd = active;
            save_gestures_or_show_error(anc_w.upcast_ref(), &c);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let rb_w = Rc::clone(&rebuild);
        let anc_w = outer.clone();
        add_btn.connect_clicked(move |btn| {
            let cfg_cb = Rc::clone(&cfg_w);
            let rb_cb = Rc::clone(&rb_w);
            let anc_cb = anc_w.clone();
            open_mouse_gesture_dialog(
                btn.upcast_ref(),
                "カスタムマウスジェスチャーを追加",
                None,
                "",
                GestureBinding::none(),
                &cfg_w,
                move |pat, bind, conflict| {
                    {
                        let mut c = cfg_cb.borrow_mut();
                        *c = GesturesConfig::load();
                        if let Some(cid) = conflict {
                            c.mouse.clear_conflict_by_id(&cid);
                        }
                        c.mouse.add_custom(&pat, bind);
                        save_gestures_or_show_error(anc_cb.upcast_ref(), &c);
                    }
                    rb_cb();
                },
            );
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        test_btn.connect_clicked(move |btn| {
            {
                *cfg_w.borrow_mut() = GesturesConfig::load();
            }
            open_mouse_gesture_test_dialog(btn.upcast_ref(), &cfg_w);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let rb_w = Rc::clone(&rebuild);
        let anc_w = outer.clone();
        reset_all_btn.connect_clicked(move |btn| {
            let alert = adw::AlertDialog::new(
                Some("マウスジェスチャーを初期値に戻しますか？"),
                Some("プリセット・ホイール・感度・カスタムジェスチャーを既定値に戻します。"),
            );
            alert.add_response("cancel", "キャンセル");
            alert.add_response("reset", "初期値に戻す");
            alert.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            alert.set_close_response("cancel");
            let cfg_cb = Rc::clone(&cfg_w);
            let rb_cb = Rc::clone(&rb_w);
            let anc_cb = anc_w.clone();
            alert.connect_response(None, move |_, resp| {
                if resp == "reset" {
                    {
                        let mut c = cfg_cb.borrow_mut();
                        *c = GesturesConfig::load();
                        c.mouse.reset_all();
                        c.mouse.threshold_px = DEFAULT_MOUSE_THRESHOLD_PX;
                        save_gestures_or_show_error(anc_cb.upcast_ref(), &c);
                    }
                    rb_cb();
                }
            });
            alert.present(Some(btn));
        });
    }

    outer.append(&page);
    outer
}
