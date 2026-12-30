//! Trackpad peripheral settings (`org.gnome.desktop.peripherals.touchpad`)
//! and Ringo multi-finger trackpad gesture configuration (`~/.config/ringo/gestures.json`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use ringo_common::gestures::{
    GesturesConfig, TrackpadGestureKind, DEFAULT_PINCH_THRESHOLD, DEFAULT_SWIPE_THRESHOLD,
    MAX_PINCH_THRESHOLD, MAX_SWIPE_THRESHOLD, MIN_PINCH_THRESHOLD, MIN_SWIPE_THRESHOLD,
    TRACKPAD_SLOTS,
};

use crate::gestures_ui::{
    build_gesture_action_row, build_gsettings_combo, build_gsettings_range, build_gsettings_switch,
    save_gestures_or_show_error,
};
use crate::helpers;
use crate::schema::StrChoice;

const TOUCHPAD_SCHEMA: &str = "org.gnome.desktop.peripherals.touchpad";

const CLICK_METHOD_CHOICES: &[StrChoice] = &[
    StrChoice {
        value: "fingers",
        label: "2 本指でクリック",
    },
    StrChoice {
        value: "areas",
        label: "右下の隅をクリック",
    },
    StrChoice {
        value: "default",
        label: "既定に任せる",
    },
    StrChoice {
        value: "none",
        label: "使わない",
    },
];

const SEND_EVENTS_CHOICES: &[StrChoice] = &[
    StrChoice {
        value: "enabled",
        label: "常に使う",
    },
    StrChoice {
        value: "disabled-on-external-mouse",
        label: "マウス接続中は使わない",
    },
    StrChoice {
        value: "disabled",
        label: "使わない",
    },
];

fn slot_badge_subtitle(kind: TrackpadGestureKind, base: Option<&str>) -> String {
    let kind_hint = match kind {
        TrackpadGestureKind::Swipe => "スワイプ",
        TrackpadGestureKind::Pinch => "ピンチ",
        TrackpadGestureKind::Hold => "ホールド",
    };
    match base {
        Some(b) => format!("{kind_hint} · {b}"),
        None => kind_hint.to_string(),
    }
}

pub fn build_trackpad_page() -> gtk::Box {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page = adw::PreferencesPage::new();

    if let Some(settings) = helpers::try_settings(TOUCHPAD_SCHEMA) {
        let point_group = adw::PreferencesGroup::builder()
            .title("ポイントとクリック")
            .description("Ringo コンポジタ (libinput) へ即時反映されます")
            .build();
        point_group.add(&build_gsettings_range(
            &settings,
            "speed",
            "軌跡の速さ",
            None,
            -1.0,
            1.0,
            0.05,
            2,
        ));
        point_group.add(&build_gsettings_switch(
            &settings,
            "tap-to-click",
            "タップでクリック",
            None,
        ));
        point_group.add(&build_gsettings_switch(
            &settings,
            "tap-and-drag",
            "タップしたまま動かしてドラッグ",
            None,
        ));
        point_group.add(&build_gsettings_combo(
            &settings,
            "click-method",
            "副ボタンのクリック",
            Some("macOS は 2 本指でのクリック"),
            CLICK_METHOD_CHOICES,
        ));
        page.add(&point_group);

        let scroll_group = adw::PreferencesGroup::builder()
            .title("スクロールとズーム")
            .description("2 本指ピンチズームは常に各アプリケーションへ直接転送されます")
            .build();
        scroll_group.add(&build_gsettings_switch(
            &settings,
            "natural-scroll",
            "ナチュラルスクロール",
            Some("macOS と同じ向き"),
        ));
        scroll_group.add(&build_gsettings_switch(
            &settings,
            "two-finger-scrolling-enabled",
            "2 本指でスクロール",
            None,
        ));
        page.add(&scroll_group);
    }

    // --- Trackpad Gestures (gestures.json) ---
    let cfg = Rc::new(RefCell::new(GesturesConfig::load()));
    let suppress_ui = Rc::new(Cell::new(false));

    let gesture_group = adw::PreferencesGroup::builder()
        .title("トラックパッドジェスチャー")
        .description("3 本指・4 本指のスワイプ、ピンチ、ホールドを Ringo シェルへ即時反映します")
        .build();

    let reset_all_btn = gtk::Button::with_label("初期値に戻す");
    reset_all_btn.add_css_class("flat");
    reset_all_btn.set_valign(gtk::Align::Center);
    gesture_group.set_header_suffix(Some(&reset_all_btn));

    let enabled_row = adw::SwitchRow::builder()
        .title("トラックパッドジェスチャーを有効にする")
        .subtitle("無効にするとマルチフィンガージェスチャーをアプリへそのまま渡します")
        .active(cfg.borrow().trackpad.enabled)
        .build();
    gesture_group.add(&enabled_row);

    let invert_row = adw::SwitchRow::builder()
        .title("左右スワイプの方向を反転")
        .subtitle("ナチュラルスクロール感覚で左右ワークスペース移動を入れ替えます")
        .active(cfg.borrow().trackpad.invert_horizontal)
        .build();
    gesture_group.add(&invert_row);

    // Swipe sensitivity slider
    let swipe_row = adw::ActionRow::builder()
        .title("スワイプの認識しきい値")
        .subtitle("小さいほど軽い指の移動で反応します")
        .build();
    let swipe_scale = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        MIN_SWIPE_THRESHOLD,
        MAX_SWIPE_THRESHOLD,
        5.0,
    );
    helpers::disable_scale_scroll(&swipe_scale);
    swipe_scale.set_draw_value(false);
    swipe_scale.set_digits(0);
    swipe_scale.set_size_request(132, -1);
    swipe_scale.set_valign(gtk::Align::Center);
    swipe_scale.add_css_class("settings-range-scale");
    let swipe_spin = gtk::SpinButton::with_range(MIN_SWIPE_THRESHOLD, MAX_SWIPE_THRESHOLD, 5.0);
    swipe_spin.set_digits(0);
    swipe_spin.set_numeric(true);
    swipe_spin.set_width_chars(4);
    swipe_spin.set_max_width_chars(5);
    swipe_spin.set_valign(gtk::Align::Center);
    swipe_spin.add_css_class("settings-range-spin");
    swipe_scale
        .adjustment()
        .bind_property("value", &swipe_spin.adjustment(), "value")
        .bidirectional()
        .build();
    swipe_scale.set_value(cfg.borrow().trackpad.clamped_swipe_threshold());
    let swipe_ctrls = app_common::make_box(false, 8, "settings-range-controls");
    swipe_ctrls.set_valign(gtk::Align::Center);
    swipe_ctrls.append(&swipe_scale);
    swipe_ctrls.append(&swipe_spin);
    swipe_row.add_suffix(&swipe_ctrls);
    gesture_group.add(&swipe_row);

    // Pinch sensitivity slider
    let pinch_row = adw::ActionRow::builder()
        .title("ピンチの認識しきい値")
        .subtitle("0.15 で軽い変化、0.50 で大きく指を広げた/つまんだ時に反応")
        .build();
    let pinch_scale = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        MIN_PINCH_THRESHOLD,
        MAX_PINCH_THRESHOLD,
        0.05,
    );
    helpers::disable_scale_scroll(&pinch_scale);
    pinch_scale.set_draw_value(false);
    pinch_scale.set_digits(2);
    pinch_scale.set_size_request(132, -1);
    pinch_scale.set_valign(gtk::Align::Center);
    pinch_scale.add_css_class("settings-range-scale");
    let pinch_spin = gtk::SpinButton::with_range(MIN_PINCH_THRESHOLD, MAX_PINCH_THRESHOLD, 0.05);
    pinch_spin.set_digits(2);
    pinch_spin.set_numeric(true);
    pinch_spin.set_width_chars(4);
    pinch_spin.set_max_width_chars(5);
    pinch_spin.set_valign(gtk::Align::Center);
    pinch_spin.add_css_class("settings-range-spin");
    pinch_scale
        .adjustment()
        .bind_property("value", &pinch_spin.adjustment(), "value")
        .bidirectional()
        .build();
    pinch_scale.set_value(cfg.borrow().trackpad.clamped_pinch_threshold());
    let pinch_ctrls = app_common::make_box(false, 8, "settings-range-controls");
    pinch_ctrls.set_valign(gtk::Align::Center);
    pinch_ctrls.append(&pinch_scale);
    pinch_ctrls.append(&pinch_spin);
    pinch_row.add_suffix(&pinch_ctrls);
    gesture_group.add(&pinch_row);

    let osd_row = adw::SwitchRow::builder()
        .title("ジェスチャー発動時に OSD を表示")
        .active(cfg.borrow().trackpad.show_osd)
        .build();
    gesture_group.add(&osd_row);

    page.add(&gesture_group);

    let three_finger_group = adw::PreferencesGroup::builder()
        .title("3 本指ジェスチャー")
        .description("「無効」にした操作はアプリへそのまま転送されます")
        .build();
    let three_finger_list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    three_finger_group.add(&three_finger_list);
    page.add(&three_finger_group);

    let four_finger_group = adw::PreferencesGroup::builder()
        .title("4 本指ジェスチャー")
        .description("4 本指スワイプ・ピンチ・ホールドに任意の操作を割り当てます")
        .build();
    let four_finger_list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    four_finger_group.add(&four_finger_list);
    page.add(&four_finger_group);

    if let Some(settings) = helpers::try_settings(TOUCHPAD_SCHEMA) {
        let other_group = adw::PreferencesGroup::builder().title("その他").build();
        other_group.add(&build_gsettings_switch(
            &settings,
            "disable-while-typing",
            "入力中は無効にする",
            None,
        ));
        other_group.add(&build_gsettings_combo(
            &settings,
            "send-events",
            "トラックパッドを使う",
            None,
            SEND_EVENTS_CHOICES,
        ));
        page.add(&other_group);
    }

    let sync_sensitivity = {
        let inv = invert_row.clone();
        let swp = swipe_row.clone();
        let pnc = pinch_row.clone();
        let osd = osd_row.clone();
        let g3 = three_finger_group.clone();
        let g4 = four_finger_group.clone();
        move |enabled: bool| {
            inv.set_sensitive(enabled);
            swp.set_sensitive(enabled);
            pnc.set_sensitive(enabled);
            osd.set_sensitive(enabled);
            g3.set_sensitive(enabled);
            g4.set_sensitive(enabled);
        }
    };
    sync_sensitivity(cfg.borrow().trackpad.enabled);

    type RebuildFn = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let rebuild_slot: RebuildFn = Rc::new(RefCell::new(None));

    let rebuild: Rc<dyn Fn()> = {
        let cfg_r = Rc::clone(&cfg);
        let sup_r = Rc::clone(&suppress_ui);
        let slot_r = Rc::clone(&rebuild_slot);
        let anc_r = outer.clone();
        let list3 = three_finger_list.clone();
        let list4 = four_finger_list.clone();
        let en_w = enabled_row.clone();
        let inv_w = invert_row.clone();
        let swp_w = swipe_scale.clone();
        let pnc_w = pinch_scale.clone();
        let osd_w = osd_row.clone();
        let sens_fn = sync_sensitivity.clone();

        Rc::new(move || {
            let snap = {
                let mut c = cfg_r.borrow_mut();
                *c = GesturesConfig::load();
                c.clone()
            };

            sup_r.set(true);
            en_w.set_active(snap.trackpad.enabled);
            inv_w.set_active(snap.trackpad.invert_horizontal);
            swp_w.set_value(snap.trackpad.clamped_swipe_threshold());
            pnc_w.set_value(snap.trackpad.clamped_pinch_threshold());
            osd_w.set_active(snap.trackpad.show_osd);
            sup_r.set(false);
            sens_fn(snap.trackpad.enabled);

            app_common::clear_box(&list3);
            app_common::clear_box(&list4);

            for &(fingers, target_box) in &[(3_u32, &list3), (4_u32, &list4)] {
                let lb = gtk::ListBox::new();
                lb.set_selection_mode(gtk::SelectionMode::None);
                lb.add_css_class("boxed-list");

                for slot in TRACKPAD_SLOTS.iter().filter(|s| s.fingers == fingers) {
                    let slot_id = slot.id;
                    let binding = snap.trackpad.effective_binding(slot_id);
                    let modified = snap.trackpad.is_slot_modified(slot_id);
                    let sub_text = slot_badge_subtitle(
                        slot.kind,
                        (slot.kind == TrackpadGestureKind::Hold).then_some("220ms 以上維持"),
                    );

                    let cfg_c = Rc::clone(&cfg_r);
                    let slot_c = Rc::clone(&slot_r);
                    let anc_c = anc_r.clone();
                    let cfg_rst = Rc::clone(&cfg_r);
                    let slot_rst = Rc::clone(&slot_r);
                    let anc_rst = anc_r.clone();

                    let row = build_gesture_action_row(
                        slot.direction_label,
                        Some(&sub_text),
                        binding,
                        modified,
                        move |next_binding| {
                            {
                                let mut c = cfg_c.borrow_mut();
                                *c = GesturesConfig::load();
                                c.trackpad.set_binding(slot_id, next_binding);
                                save_gestures_or_show_error(anc_c.upcast_ref(), &c);
                            }
                            if let Some(f) = slot_c.borrow().as_ref().cloned() {
                                f();
                            }
                        },
                        Some(move || {
                            {
                                let mut c = cfg_rst.borrow_mut();
                                *c = GesturesConfig::load();
                                c.trackpad.reset_slot(slot_id);
                                save_gestures_or_show_error(anc_rst.upcast_ref(), &c);
                            }
                            if let Some(f) = slot_rst.borrow().as_ref().cloned() {
                                f();
                            }
                        }),
                    );
                    lb.append(&row);
                }
                target_box.append(&lb);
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
                c.trackpad.enabled = active;
                save_gestures_or_show_error(anc_w.upcast_ref(), &c);
            }
            sens_fn(active);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        invert_row.connect_active_notify(move |sw| {
            if sup_w.get() {
                return;
            }
            let active = sw.is_active();
            let mut c = cfg_w.borrow_mut();
            *c = GesturesConfig::load();
            c.trackpad.invert_horizontal = active;
            save_gestures_or_show_error(anc_w.upcast_ref(), &c);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        swipe_scale.adjustment().connect_value_changed(move |adj| {
            if sup_w.get() {
                return;
            }
            let val = adj
                .value()
                .clamp(MIN_SWIPE_THRESHOLD, MAX_SWIPE_THRESHOLD)
                .round();
            let mut c = cfg_w.borrow_mut();
            *c = GesturesConfig::load();
            c.trackpad.swipe_threshold = val;
            save_gestures_or_show_error(anc_w.upcast_ref(), &c);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let sup_w = Rc::clone(&suppress_ui);
        let anc_w = outer.clone();
        pinch_scale.adjustment().connect_value_changed(move |adj| {
            if sup_w.get() {
                return;
            }
            let val = (adj.value().clamp(MIN_PINCH_THRESHOLD, MAX_PINCH_THRESHOLD) * 100.0).round()
                / 100.0;
            let mut c = cfg_w.borrow_mut();
            *c = GesturesConfig::load();
            c.trackpad.pinch_threshold = val;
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
            c.trackpad.show_osd = active;
            save_gestures_or_show_error(anc_w.upcast_ref(), &c);
        });
    }
    {
        let cfg_w = Rc::clone(&cfg);
        let rb_w = Rc::clone(&rebuild);
        let anc_w = outer.clone();
        reset_all_btn.connect_clicked(move |btn| {
            let alert = adw::AlertDialog::new(
                Some("トラックパッドジェスチャーを初期値に戻しますか？"),
                Some("3 本指・4 本指の割り当てと感度設定を既定値に戻します。"),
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
                        c.trackpad.reset_all();
                        // Keep default threshold fields explicit
                        c.trackpad.swipe_threshold = DEFAULT_SWIPE_THRESHOLD;
                        c.trackpad.pinch_threshold = DEFAULT_PINCH_THRESHOLD;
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
