//! Shared GSettings row builders, GestureBinding action picker, custom command dialog,
//! and interactive left-drag Cairo stroke pad for Trackpad & Mouse settings pages.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use ringo_common::gestures::{
    GestureBinding, GesturesConfig, StrokeRecognizer, DEFAULT_MOUSE_THRESHOLD_PX, GESTURE_ACTIONS,
};

use crate::helpers;
use crate::schema::StrChoice;

pub fn build_gsettings_switch(
    settings: &gio::Settings,
    key: &str,
    title: &str,
    subtitle: Option<&str>,
) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder().title(title).build();
    if let Some(sub) = subtitle {
        row.set_subtitle(sub);
    }
    settings
        .bind(key, &row, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    row
}

pub fn build_gsettings_combo(
    settings: &gio::Settings,
    key: &'static str,
    title: &str,
    subtitle: Option<&str>,
    choices: &'static [StrChoice],
) -> adw::ComboRow {
    let labels: Vec<&str> = choices.iter().map(|c| c.label).collect();
    let row = adw::ComboRow::builder().title(title).build();
    if let Some(sub) = subtitle {
        row.set_subtitle(sub);
    }
    row.set_model(Some(&gtk::StringList::new(&labels)));

    let cur = settings.string(key);
    if let Some(pos) = choices.iter().position(|c| c.value == cur.as_str()) {
        row.set_selected(pos as u32);
    }

    let settings_sel = settings.clone();
    row.connect_selected_notify(move |combo| {
        if let Some(choice) = choices.get(combo.selected() as usize) {
            let _ = settings_sel.set_string(key, choice.value);
        }
    });

    let row_weak = row.downgrade();
    settings.connect_changed(Some(key), move |s, k| {
        let Some(combo) = row_weak.upgrade() else {
            return;
        };
        let val = s.string(k);
        if let Some(pos) = choices.iter().position(|c| c.value == val.as_str()) {
            let pos_u32 = pos as u32;
            if combo.selected() != pos_u32 {
                combo.set_selected(pos_u32);
            }
        }
    });

    row
}

#[allow(clippy::too_many_arguments)]
pub fn build_gsettings_range(
    settings: &gio::Settings,
    key: &str,
    title: &str,
    subtitle: Option<&str>,
    lo: f64,
    hi: f64,
    step: f64,
    digits: u32,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).build();
    if let Some(sub) = subtitle {
        row.set_subtitle(sub);
    }
    let p = digits as usize;
    let range_tip = format!("範囲: {lo:.p$} 〜 {hi:.p$}");

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, lo, hi, step);
    helpers::disable_scale_scroll(&scale);
    scale.set_draw_value(false);
    scale.set_digits(digits as i32);
    scale.set_hexpand(false);
    scale.set_size_request(132, -1);
    scale.set_valign(gtk::Align::Center);
    scale.set_tooltip_text(Some(&range_tip));
    scale.add_css_class("settings-range-scale");

    let entry = gtk::SpinButton::with_range(lo, hi, step);
    entry.set_digits(digits);
    entry.set_numeric(true);
    entry.set_width_chars(4);
    entry.set_max_width_chars(5);
    entry.set_valign(gtk::Align::Center);
    entry.set_tooltip_text(Some(&range_tip));
    entry.add_css_class("settings-range-spin");

    settings
        .bind(key, &scale.adjustment(), "value")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    settings
        .bind(key, &entry.adjustment(), "value")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();

    let controls = app_common::make_box(false, 8, "settings-range-controls");
    controls.set_valign(gtk::Align::Center);
    controls.append(&scale);
    controls.append(&entry);
    row.add_suffix(&controls);
    row
}

#[allow(clippy::too_many_arguments)]
pub fn build_gsettings_int(
    settings: &gio::Settings,
    key: &str,
    title: &str,
    subtitle: Option<&str>,
    lo: f64,
    hi: f64,
    step: f64,
) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(lo, hi, step);
    row.set_title(title);
    if let Some(sub) = subtitle {
        row.set_subtitle(sub);
    }
    row.set_digits(0);
    settings
        .bind(key, &row, "value")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    row
}

pub fn save_gestures_or_show_error(anchor: &gtk::Widget, cfg: &GesturesConfig) -> bool {
    if let Err(err) = cfg.save() {
        helpers::show_error_for(
            anchor,
            "ジェスチャー設定の保存に失敗しました",
            &format!("gestures.json へ書き込めませんでした: {err}"),
        );
        return false;
    }
    true
}

pub fn open_custom_command_dialog<F, C>(
    anchor: &gtk::Widget,
    title: &str,
    current_cmd: &str,
    on_save: F,
    on_cancel: C,
) where
    F: Fn(String) + 'static,
    C: Fn() + 'static,
{
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(440)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(14);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);

    let entry = gtk::Entry::new();
    entry.set_text(current_cmd);
    entry.set_placeholder_text(Some("例: ringo-terminal -e btop"));
    body.append(&entry);

    let hint = gtk::Label::new(Some(
        "ジェスチャーの実行時に起動するシェルコマンドを入力してください。",
    ));
    hint.set_xalign(0.0);
    hint.set_wrap(true);
    hint.add_css_class("caption");
    hint.add_css_class("dimmed");
    body.append(&hint);

    let err_lbl = gtk::Label::new(Some("コマンドを入力してください"));
    err_lbl.set_xalign(0.0);
    err_lbl.add_css_class("error");
    err_lbl.set_visible(false);
    body.append(&err_lbl);

    let btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btns.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("キャンセル");
    let save = gtk::Button::with_label("保存");
    save.add_css_class("suggested-action");
    btns.append(&cancel);
    btns.append(&save);
    body.append(&btns);

    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let committed = Rc::new(Cell::new(false));
    let on_save = Rc::new(on_save);
    let on_cancel = Rc::new(on_cancel);

    {
        let dlg = dialog.clone();
        cancel.connect_clicked(move |_| {
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let entry_s = entry.clone();
        let err_s = err_lbl.clone();
        let cb = Rc::clone(&on_save);
        let flag = Rc::clone(&committed);
        save.connect_clicked(move |_| {
            let cmd = entry_s.text().trim().to_string();
            if cmd.is_empty() {
                err_s.set_visible(true);
                return;
            }
            flag.set(true);
            cb(cmd);
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let err_a = err_lbl.clone();
        let cb = Rc::clone(&on_save);
        let flag = Rc::clone(&committed);
        entry.connect_activate(move |e| {
            let cmd = e.text().trim().to_string();
            if cmd.is_empty() {
                err_a.set_visible(true);
                return;
            }
            flag.set(true);
            cb(cmd);
            dlg.close();
        });
    }
    {
        let flag = Rc::clone(&committed);
        let cancel_cb = Rc::clone(&on_cancel);
        dialog.connect_closed(move |_| {
            if !flag.get() {
                cancel_cb();
            }
        });
    }

    dialog.present(Some(anchor));
    entry.grab_focus();
}

pub struct BindingPicker {
    pub container: gtk::Box,
    pub dropdown: gtk::DropDown,
    pub edit_cmd_btn: gtk::Button,
    current: Rc<RefCell<GestureBinding>>,
    suppress: Rc<Cell<bool>>,
}

impl BindingPicker {
    pub fn new<F>(initial: GestureBinding, on_change: F) -> Self
    where
        F: Fn(GestureBinding) + 'static,
    {
        let labels: Vec<&str> = GESTURE_ACTIONS.iter().map(|a| a.label).collect();
        let model = gtk::StringList::new(&labels);
        let expr = gtk::PropertyExpression::new(
            gtk::StringObject::static_type(),
            None::<gtk::Expression>,
            "string",
        );
        let dropdown = gtk::DropDown::new(Some(model), Some(expr));
        dropdown.set_enable_search(true);
        dropdown.set_search_match_mode(gtk::StringFilterMatchMode::Substring);
        dropdown.set_valign(gtk::Align::Center);
        dropdown.add_css_class("gesture-action-dropdown");

        let edit_cmd_btn = gtk::Button::from_icon_name("document-edit-symbolic");
        edit_cmd_btn.set_valign(gtk::Align::Center);
        edit_cmd_btn.add_css_class("flat");
        edit_cmd_btn.set_tooltip_text(Some("カスタムコマンドを編集"));

        let container = app_common::make_box(false, 6, "");
        container.set_valign(gtk::Align::Center);
        container.append(&dropdown);
        container.append(&edit_cmd_btn);

        let current = Rc::new(RefCell::new(initial.canonicalized()));
        let suppress = Rc::new(Cell::new(false));
        let on_change = Rc::new(on_change);

        let sync_ui = |cur: &GestureBinding, dd: &gtk::DropDown, btn: &gtk::Button, sup: &Cell<bool>| {
            let idx = GESTURE_ACTIONS
                .iter()
                .position(|a| a.id == cur.action)
                .unwrap_or(0) as u32;
            sup.set(true);
            dd.set_selected(idx);
            sup.set(false);
            let is_custom = cur.is_custom();
            btn.set_visible(is_custom);
            if is_custom {
                let cmd = cur.command.as_deref().unwrap_or("");
                btn.set_tooltip_text(Some(&format!("コマンドを編集: {cmd}")));
            }
        };
        sync_ui(&current.borrow(), &dropdown, &edit_cmd_btn, &suppress);

        {
            let cur_r = Rc::clone(&current);
            let sup_r = Rc::clone(&suppress);
            let cb_r = Rc::clone(&on_change);
            let btn_r = edit_cmd_btn.clone();
            dropdown.connect_selected_notify(move |dd| {
                if sup_r.get() {
                    return;
                }
                let sel_idx = dd.selected() as usize;
                let Some(def) = GESTURE_ACTIONS.get(sel_idx) else {
                    return;
                };
                if def.id == "custom" {
                    let prev = cur_r.borrow().clone();
                    let cur_cmd = prev.command.clone().unwrap_or_default();
                    let cur_ok = Rc::clone(&cur_r);
                    let sup_ok = Rc::clone(&sup_r);
                    let cb_ok = Rc::clone(&cb_r);
                    let dd_ok = dd.clone();
                    let btn_ok = btn_r.clone();

                    let cur_cancel = Rc::clone(&cur_r);
                    let sup_cancel = Rc::clone(&sup_r);
                    let dd_cancel = dd.clone();
                    let btn_cancel = btn_r.clone();

                    open_custom_command_dialog(
                        dd.upcast_ref(),
                        "カスタムコマンドを設定",
                        &cur_cmd,
                        move |new_cmd| {
                            let next = GestureBinding::custom(new_cmd);
                            *cur_ok.borrow_mut() = next.clone();
                            let idx = GESTURE_ACTIONS
                                .iter()
                                .position(|a| a.id == next.action)
                                .unwrap_or(0) as u32;
                            sup_ok.set(true);
                            dd_ok.set_selected(idx);
                            sup_ok.set(false);
                            btn_ok.set_visible(true);
                            btn_ok.set_tooltip_text(Some(&format!(
                                "コマンドを編集: {}",
                                next.command.as_deref().unwrap_or("")
                            )));
                            cb_ok(next);
                        },
                        move || {
                            let prev_snapshot = cur_cancel.borrow().clone();
                            let idx = GESTURE_ACTIONS
                                .iter()
                                .position(|a| a.id == prev_snapshot.action)
                                .unwrap_or(0) as u32;
                            sup_cancel.set(true);
                            dd_cancel.set_selected(idx);
                            sup_cancel.set(false);
                            btn_cancel.set_visible(prev_snapshot.is_custom());
                        },
                    );
                } else {
                    let next = GestureBinding::builtin(def.id);
                    let changed = *cur_r.borrow() != next;
                    if changed {
                        *cur_r.borrow_mut() = next.clone();
                        btn_r.set_visible(false);
                        cb_r(next);
                    }
                }
            });
        }

        {
            let cur_r = Rc::clone(&current);
            let cb_r = Rc::clone(&on_change);
            edit_cmd_btn.connect_clicked(move |btn| {
                let cur_cmd = cur_r.borrow().command.clone().unwrap_or_default();
                let cur_ok = Rc::clone(&cur_r);
                let cb_ok = Rc::clone(&cb_r);
                let btn_ok = btn.clone();
                open_custom_command_dialog(
                    btn.upcast_ref(),
                    "カスタムコマンドを編集",
                    &cur_cmd,
                    move |new_cmd| {
                        let next = GestureBinding::custom(new_cmd);
                        *cur_ok.borrow_mut() = next.clone();
                        btn_ok.set_tooltip_text(Some(&format!(
                            "コマンドを編集: {}",
                            next.command.as_deref().unwrap_or("")
                        )));
                        cb_ok(next);
                    },
                    || {},
                );
            });
        }

        Self {
            container,
            dropdown,
            edit_cmd_btn,
            current,
            suppress,
        }
    }

    #[allow(dead_code)]
    pub fn set_binding(&self, binding: &GestureBinding) {
        let canon = binding.canonicalized();
        *self.current.borrow_mut() = canon.clone();
        let idx = GESTURE_ACTIONS
            .iter()
            .position(|a| a.id == canon.action)
            .unwrap_or(0) as u32;
        self.suppress.set(true);
        self.dropdown.set_selected(idx);
        self.suppress.set(false);
        self.edit_cmd_btn.set_visible(canon.is_custom());
        if canon.is_custom() {
            let cmd = canon.command.as_deref().unwrap_or("");
            self.edit_cmd_btn
                .set_tooltip_text(Some(&format!("コマンドを編集: {cmd}")));
        }
    }
}

pub fn build_gesture_action_row<F, R>(
    title: &str,
    subtitle: Option<&str>,
    binding: GestureBinding,
    is_modified: bool,
    on_change: F,
    on_reset: Option<R>,
) -> adw::ActionRow
where
    F: Fn(GestureBinding) + 'static,
    R: Fn() + 'static,
{
    let row = adw::ActionRow::builder().title(title).build();
    let effective_sub = if binding.is_custom() {
        binding
            .command
            .as_deref()
            .map(|c| format!("コマンド: {c}"))
            .or_else(|| subtitle.map(|s| s.to_string()))
    } else {
        subtitle.map(|s| s.to_string())
    };
    if let Some(sub) = effective_sub {
        row.set_subtitle(&sub);
    }

    let picker = BindingPicker::new(binding, on_change);
    row.add_suffix(&picker.container);

    if is_modified {
        if let Some(reset_cb) = on_reset {
            let reset_btn = gtk::Button::from_icon_name("edit-undo-symbolic");
            reset_btn.set_valign(gtk::Align::Center);
            reset_btn.set_tooltip_text(Some("初期値に戻す"));
            reset_btn.add_css_class("flat");
            reset_btn.connect_clicked(move |_| reset_cb());
            row.add_suffix(&reset_btn);
        }
    }

    row
}

pub struct StrokePad {
    pub frame: gtk::Frame,
    pub area: gtk::DrawingArea,
    recognizer: Rc<RefCell<StrokeRecognizer>>,
    threshold_px: Rc<Cell<f64>>,
}

impl StrokePad {
    pub fn new<U, E>(initial_threshold_px: f64, on_update: U, on_end: E) -> Self
    where
        U: Fn(String, String, bool) + 'static,
        E: Fn(String, String, bool) + 'static,
    {
        let area = gtk::DrawingArea::new();
        area.set_content_height(172);
        area.set_hexpand(true);
        area.set_vexpand(false);
        area.add_css_class("gesture-pad-area");

        let frame = gtk::Frame::new(None);
        frame.add_css_class("gesture-pad-frame");
        frame.set_child(Some(&area));

        let thresh = if initial_threshold_px.is_finite() {
            initial_threshold_px
        } else {
            DEFAULT_MOUSE_THRESHOLD_PX
        };
        let threshold_px = Rc::new(Cell::new(thresh));
        let recognizer = Rc::new(RefCell::new(StrokeRecognizer::new((0.0, 0.0), thresh)));
        let drag_start = Rc::new(Cell::new((0.0, 0.0)));
        let has_drawn = Rc::new(Cell::new(false));

        {
            let rec_d = Rc::clone(&recognizer);
            let drawn_d = Rc::clone(&has_drawn);
            area.set_draw_func(move |_area, cr, width, height| {
                let w = f64::from(width);
                let h = f64::from(height);
                let dark = adw::StyleManager::default().is_dark();

                // Subtle dot grid
                if dark {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.07);
                } else {
                    cr.set_source_rgba(0.0, 0.0, 0.0, 0.07);
                }
                let mut gx = 18.0;
                while gx < w - 10.0 {
                    let mut gy = 18.0;
                    while gy < h - 10.0 {
                        cr.arc(gx, gy, 1.1, 0.0, std::f64::consts::TAU);
                        let _ = cr.fill();
                        gy += 22.0;
                    }
                    gx += 22.0;
                }

                let (pts, active, arrows) = {
                    let r = rec_d.borrow();
                    (r.points().to_vec(), r.is_active(), r.arrows())
                };

                if !drawn_d.get() || pts.len() < 2 {
                    if dark {
                        cr.set_source_rgba(1.0, 1.0, 1.0, 0.42);
                    } else {
                        cr.set_source_rgba(0.0, 0.0, 0.0, 0.42);
                    }
                    cr.set_font_size(12.5);
                    let msg = "ここを左ボタンでドラッグしてジェスチャーを描画";
                    if let Ok(ext) = cr.text_extents(msg) {
                        cr.move_to((w - ext.width()) * 0.5 - ext.x_bearing(), h * 0.5 + 4.0);
                        let _ = cr.show_text(msg);
                    }
                    return;
                }

                // Glow path
                cr.set_line_cap(cairo::LineCap::Round);
                cr.set_line_join(cairo::LineJoin::Round);
                if active {
                    cr.set_source_rgba(0.21, 0.52, 0.90, 0.25);
                } else {
                    cr.set_source_rgba(0.55, 0.58, 0.65, 0.20);
                }
                cr.set_line_width(10.0);
                cr.move_to(pts[0].0, pts[0].1);
                for &(px, py) in &pts[1..] {
                    cr.line_to(px, py);
                }
                let _ = cr.stroke();

                // Crisp path
                if active {
                    cr.set_source_rgba(0.21, 0.52, 0.90, 0.95);
                } else {
                    cr.set_source_rgba(0.55, 0.58, 0.65, 0.75);
                }
                cr.set_line_width(3.6);
                cr.move_to(pts[0].0, pts[0].1);
                for &(px, py) in &pts[1..] {
                    cr.line_to(px, py);
                }
                let _ = cr.stroke();

                // Start & end points
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.90);
                cr.arc(pts[0].0, pts[0].1, 4.5, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();

                if let Some(&(ex, ey)) = pts.last() {
                    cr.set_source_rgba(0.21, 0.52, 0.90, 1.0);
                    cr.arc(ex, ey, 5.5, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                }

                if !arrows.is_empty() {
                    if dark {
                        cr.set_source_rgba(0.95, 0.97, 1.0, 0.85);
                    } else {
                        cr.set_source_rgba(0.12, 0.14, 0.20, 0.85);
                    }
                    cr.set_font_size(14.0);
                    cr.move_to(12.0, 22.0);
                    let _ = cr.show_text(&arrows);
                }
            });
        }

        // Left-button drag only (`set_button(1)`), avoiding compositor mouse gesture trigger buttons.
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        let on_update = Rc::new(on_update);
        let on_end = Rc::new(on_end);

        {
            let rec_b = Rc::clone(&recognizer);
            let thresh_b = Rc::clone(&threshold_px);
            let start_b = Rc::clone(&drag_start);
            let drawn_b = Rc::clone(&has_drawn);
            let area_b = area.clone();
            let upd_b = Rc::clone(&on_update);
            drag.connect_drag_begin(move |_, sx, sy| {
                start_b.set((sx, sy));
                drawn_b.set(true);
                {
                    let mut r = rec_b.borrow_mut();
                    *r = StrokeRecognizer::new((sx, sy), thresh_b.get());
                }
                area_b.queue_draw();
                upd_b(String::new(), String::new(), false);
            });
        }
        {
            let rec_u = Rc::clone(&recognizer);
            let start_u = Rc::clone(&drag_start);
            let area_u = area.clone();
            let upd_u = Rc::clone(&on_update);
            drag.connect_drag_update(move |_, dx, dy| {
                let (sx, sy) = start_u.get();
                let (pat, arrows, active) = {
                    let mut r = rec_u.borrow_mut();
                    r.update((sx + dx, sy + dy));
                    (r.pattern(), r.arrows(), r.is_active())
                };
                area_u.queue_draw();
                upd_u(pat, arrows, active);
            });
        }
        {
            let rec_e = Rc::clone(&recognizer);
            let area_e = area.clone();
            let end_e = Rc::clone(&on_end);
            drag.connect_drag_end(move |_, _, _| {
                let (pat, arrows, active) = {
                    let r = rec_e.borrow();
                    (r.pattern(), r.arrows(), r.is_active())
                };
                area_e.queue_draw();
                end_e(pat, arrows, active);
            });
        }
        area.add_controller(drag);

        Self {
            frame,
            area,
            recognizer,
            threshold_px,
        }
    }

    pub fn clear(&self) {
        let thresh = self.threshold_px.get();
        *self.recognizer.borrow_mut() = StrokeRecognizer::new((0.0, 0.0), thresh);
        self.area.queue_draw();
    }
}
