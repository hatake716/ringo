//! Individual PWM channel control card matching `cards.py`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use app_common::{make_box, make_label};
use serde_json::Value;

use crate::fan_core::{preset_config, validate_config, Draft};
use crate::fan_widgets::Sparkline;
use crate::scale::{scaled_i32, scaled_spacing, LayoutState};

pub struct FanCard {
    pub widget: gtk::Box,
    pub id: String,
    syncing: Cell<bool>,
    pub minimum_percent: Cell<i64>,
    limit_adjusted: Cell<bool>,
    draft_mode: Cell<u32>,
    draft_percent: Cell<i64>,
    draft_config: RefCell<Value>,
    pairing: RefCell<Option<String>>,
    fan_ids: RefCell<Vec<Option<String>>>,
    history: RefCell<Vec<Option<f64>>>,
    history_pairing: RefCell<Option<String>>,
    last_sample_time: Cell<Option<Instant>>,

    alias_entry: gtk::Entry,
    pct_label: gtk::Label,
    mode_label: gtk::Label,
    rpm_label: gtk::Label,
    sparkline: Sparkline,
    mode_row: gtk::Box,
    mode_caption: gtk::Label,
    mode_drop: gtk::DropDown,
    fixed_scale: gtk::Scale,
    limit_label: gtk::Label,
    curve_box: gtk::Box,
    curve_summary: gtk::Label,
    orig_text: gtk::Label,
    curve_info: gtk::Label,
    apply_btn: gtk::Button,
    restore_btn: gtk::Button,
    pairing_row: gtk::Box,
    pairing_caption: gtk::Label,
    pairing_drop: gtk::DropDown,
}

impl FanCard {
    pub fn new(
        control_id: &str,
        default_name: &str,
        on_apply: Rc<dyn Fn(Rc<FanCard>)>,
        on_restore: Rc<dyn Fn(Rc<FanCard>)>,
        on_edit: Rc<dyn Fn(Rc<FanCard>)>,
        on_metadata: Rc<dyn Fn(Rc<FanCard>)>,
    ) -> Rc<Self> {
        let widget = make_box(true, 12, "sm-card sm-fan-card");

        let header = make_box(true, 2, "");
        widget.append(&header);

        let alias_entry = gtk::Entry::builder()
            .max_length(80)
            .width_chars(8)
            .placeholder_text(default_name)
            .text(default_name)
            .build();
        alias_entry.add_css_class("sm-inline-entry");
        header.append(&alias_entry);

        let sub_label = make_label(default_name, "sm-caption", false, false, true);
        sub_label.set_tooltip_text(Some(control_id));
        header.append(&sub_label);

        let status_row = make_box(false, 10, "");
        status_row.set_valign(gtk::Align::Center);
        widget.append(&status_row);

        let pct_label = make_label("—", "sm-metric-value", false, false, false);
        status_row.append(&pct_label);

        let mode_label = make_label("未接続", "sm-badge neutral", false, false, false);
        mode_label.set_valign(gtk::Align::Center);
        status_row.append(&mode_label);

        let rpm_label = make_label("— RPM", "sm-caption", false, false, true);
        rpm_label.set_hexpand(true);
        rpm_label.set_xalign(1.0);
        rpm_label.set_valign(gtk::Align::Center);
        status_row.append(&rpm_label);

        let sparkline = Sparkline::new();
        sparkline.widget.set_visible(false);
        widget.append(&sparkline.widget);

        widget.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let mode_row = make_box(false, 10, "");
        mode_row.set_valign(gtk::Align::Center);
        let mode_caption = make_label("制御モード", "sm-caption", false, false, false);
        mode_caption.set_size_request(88, -1);
        let mode_drop = gtk::DropDown::from_strings(&["元の制御", "固定速度", "温度カーブ"]);
        mode_drop.set_selected(0);
        mode_drop.set_hexpand(true);
        mode_row.append(&mode_caption);
        mode_row.append(&mode_drop);
        widget.append(&mode_row);

        let fixed_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 30.0, 100.0, 1.0);
        fixed_scale.set_value(60.0);
        fixed_scale.set_draw_value(true);
        fixed_scale.set_hexpand(true);
        fixed_scale.set_visible(false);
        widget.append(&fixed_scale);

        let limit_label = make_label("", "sm-caption", true, false, false);
        widget.append(&limit_label);

        let curve_box = make_box(false, 8, "");
        curve_box.set_valign(gtk::Align::Center);
        let curve_summary = make_label("", "sm-muted", true, false, false);
        curve_summary.set_hexpand(true);
        curve_box.append(&curve_summary);
        let edit_btn = gtk::Button::with_label("編集…");
        curve_box.append(&edit_btn);
        curve_box.set_visible(false);
        widget.append(&curve_box);

        let orig_text = make_label("操作前の設定に戻します", "sm-caption", true, false, false);
        orig_text.set_visible(true);
        widget.append(&orig_text);

        let curve_info = make_label("", "sm-badge ok", false, false, false);
        curve_info.set_halign(gtk::Align::Start);
        curve_info.set_visible(false);
        widget.append(&curve_info);

        let pairing_row = make_box(false, 10, "");
        pairing_row.set_valign(gtk::Align::Center);
        let pairing_caption = make_label("回転数センサー", "sm-caption", false, false, false);
        pairing_caption.set_size_request(88, -1);
        let pairing_drop = gtk::DropDown::builder()
            .model(&gtk::StringList::new(&["回転数入力を選択"]))
            .hexpand(true)
            .build();
        pairing_row.append(&pairing_caption);
        pairing_row.append(&pairing_drop);
        widget.append(&pairing_row);

        let btn_row = make_box(false, 8, "");
        btn_row.set_halign(gtk::Align::End);
        widget.append(&btn_row);
        let restore_btn = gtk::Button::with_label("元に戻す");
        btn_row.append(&restore_btn);
        let apply_btn = gtk::Button::with_label("適用");
        apply_btn.add_css_class("suggested-action");
        btn_row.append(&apply_btn);

        let card = Rc::new(Self {
            widget,
            id: control_id.to_string(),
            syncing: Cell::new(false),
            minimum_percent: Cell::new(30),
            limit_adjusted: Cell::new(false),
            draft_mode: Cell::new(0),
            draft_percent: Cell::new(60),
            draft_config: RefCell::new(preset_config("標準").unwrap().to_value()),
            pairing: RefCell::new(None),
            fan_ids: RefCell::new(vec![None]),
            history: RefCell::new(Vec::new()),
            history_pairing: RefCell::new(None),
            last_sample_time: Cell::new(None),
            alias_entry: alias_entry.clone(),
            pct_label,
            mode_label,
            rpm_label,
            sparkline,
            mode_row,
            mode_caption,
            mode_drop: mode_drop.clone(),
            fixed_scale: fixed_scale.clone(),
            limit_label,
            curve_box,
            curve_summary,
            orig_text,
            curve_info,
            apply_btn: apply_btn.clone(),
            restore_btn: restore_btn.clone(),
            pairing_row,
            pairing_caption,
            pairing_drop: pairing_drop.clone(),
        });

        {
            let c = card.clone();
            let cb = on_metadata.clone();
            alias_entry.connect_activate(move |_| cb(c.clone()));
        }
        {
            let c = card.clone();
            mode_drop.connect_selected_notify(move |drop| {
                if c.syncing.get() {
                    return;
                }
                let idx = drop.selected();
                c.draft_mode.set(idx);
                c.fixed_scale.set_visible(idx == 1);
                c.curve_box.set_visible(idx == 2);
                c.orig_text.set_visible(idx == 0);
                c.update_curve_summary();
            });
        }
        {
            let c = card.clone();
            fixed_scale.connect_value_changed(move |s| {
                if c.syncing.get() {
                    return;
                }
                c.draft_percent.set(s.value() as i64);
                c.limit_adjusted.set(false);
            });
        }
        {
            let c = card.clone();
            edit_btn.connect_clicked(move |_| on_edit(c.clone()));
        }
        {
            let c = card.clone();
            apply_btn.connect_clicked(move |_| on_apply(c.clone()));
        }
        {
            let c = card.clone();
            restore_btn.connect_clicked(move |_| on_restore(c.clone()));
        }
        {
            let c = card.clone();
            let cb = on_metadata;
            pairing_drop.connect_selected_notify(move |drop| {
                if c.syncing.get() {
                    return;
                }
                let idx = drop.selected() as usize;
                let fid = c.fan_ids.borrow().get(idx).cloned().flatten();
                *c.pairing.borrow_mut() = fid;
                cb(c.clone());
            });
        }

        card.update_curve_summary();
        card
    }

    pub fn apply_layout(&self, state: LayoutState) {
        self.widget
            .set_spacing(scaled_spacing(12, state.scale, 7));
        self.sparkline.set_scale(state.scale);
        let stacked = state.content_width < 420;
        for (row, cap) in [
            (&self.mode_row, &self.mode_caption),
            (&self.pairing_row, &self.pairing_caption),
        ] {
            row.set_orientation(if stacked {
                gtk::Orientation::Vertical
            } else {
                gtk::Orientation::Horizontal
            });
            row.set_spacing(if stacked {
                4
            } else {
                scaled_spacing(10, state.scale, 6)
            });
            row.set_valign(if stacked {
                gtk::Align::Fill
            } else {
                gtk::Align::Center
            });
            cap.set_size_request(
                if stacked {
                    -1
                } else {
                    scaled_i32(88, state.scale, 68)
                },
                -1,
            );
        }
    }

    fn update_curve_summary(&self) {
        let cfg = self.draft_config.borrow();
        let pts = cfg
            .get("points")
            .and_then(Value::as_array)
            .map_or(0, |a| a.len());
        let max_pct = cfg.get("max_percent").and_then(Value::as_f64).unwrap_or(100.0);
        self.curve_summary
            .set_label(&format!("カーブ: {pts}点 上限{max_pct:.0}%"));
    }

    pub fn get_draft(&self) -> Draft {
        let mode = match self.draft_mode.get() {
            1 => "fixed",
            2 => "curve",
            _ => "original",
        };
        Draft {
            mode: mode.into(),
            percent: self.draft_percent.get(),
            config: self.draft_config.borrow().clone(),
        }
    }

    pub fn set_draft(&self, draft: &Draft) -> Result<(), String> {
        let mode_idx = match draft.mode.as_str() {
            "original" => 0,
            "fixed" => 1,
            "curve" => 2,
            _ => return Err("Invalid mode".into()),
        };
        if !(30..=100).contains(&draft.percent) {
            return Err("Invalid percent".into());
        }
        let canonical = validate_config(&draft.config, 30)?;
        self.syncing.set(true);
        let min_p = self.minimum_percent.get();
        self.draft_mode.set(mode_idx);
        self.limit_adjusted.set(draft.percent < min_p);
        self.draft_percent.set(draft.percent.max(min_p));
        *self.draft_config.borrow_mut() = canonical.to_value();

        self.mode_drop.set_selected(mode_idx);
        self.fixed_scale.set_value(self.draft_percent.get() as f64);
        self.update_curve_summary();

        self.orig_text.set_visible(mode_idx == 0);
        self.fixed_scale.set_visible(mode_idx == 1);
        self.curve_box.set_visible(mode_idx == 2);
        self.syncing.set(false);
        Ok(())
    }

    pub fn get_alias(&self) -> String {
        self.alias_entry.text().trim().to_string()
    }

    pub fn get_pairing(&self) -> Option<String> {
        self.pairing.borrow().clone()
    }

    pub fn set_metadata(&self, alias: &str, pairing: Option<&str>) {
        self.syncing.set(true);
        self.alias_entry.set_text(alias);
        *self.pairing.borrow_mut() = pairing.map(String::from);
        let idx = pairing
            .and_then(|p| self.fan_ids.borrow().iter().position(|x| x.as_deref() == Some(p)))
            .unwrap_or(0);
        self.pairing_drop.set_selected(idx as u32);
        self.syncing.set(false);
    }

    pub fn update_snapshot(&self, snapshot: Option<&Value>, connected: bool) {
        self.sparkline.widget.set_visible(self.pairing.borrow().is_some());
        let Some(snap) = snapshot else {
            self.pct_label.set_label("—");
            self.mode_label.set_label("未接続");
            self.rpm_label.set_label("— RPM");
            self.apply_btn.set_sensitive(false);
            self.restore_btn.set_sensitive(false);
            return;
        };

        let controls = snap.get("controls").and_then(Value::as_array);
        let control = controls.and_then(|arr| {
            arr.iter()
                .find(|c| c.get("id").and_then(Value::as_str) == Some(self.id.as_str()))
        });
        let managed: Vec<&str> = snap
            .get("session_overrides")
            .or_else(|| snap.get("managed"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        if let Some(ctrl) = control {
            let min_p = ctrl.get("min_percent").and_then(Value::as_i64).unwrap_or(30);
            self.minimum_percent.set(min_p);
            self.syncing.set(true);
            self.fixed_scale.set_range(min_p as f64, 100.0);
            if self.draft_percent.get() < min_p {
                self.draft_percent.set(min_p);
                self.limit_adjusted.set(true);
            }
            self.fixed_scale.set_value(self.draft_percent.get() as f64);
            self.syncing.set(false);

            let mut limit_text = format!("最低出力 {min_p}%");
            if self.limit_adjusted.get() {
                limit_text.push_str(" · 固定速度の下書きを最低出力に補正しました");
            }
            let mut valid_draft = true;
            if self.draft_mode.get() == 2 && validate_config(&self.draft_config.borrow(), min_p).is_err() {
                valid_draft = false;
                limit_text.push_str(" · カーブを編集して最低出力を修正してください");
            }
            self.limit_label.set_label(&limit_text);

            if let Some(pct) = ctrl.get("percent").and_then(Value::as_f64) {
                self.pct_label.set_label(&format!("{pct:.1}%"));
            } else {
                self.pct_label.set_label("—");
            }
            self.mode_label
                .set_label(ctrl.get("mode_name").and_then(Value::as_str).unwrap_or("—"));

            let can_apply = connected
                && valid_draft
                && !snap.get("unsafe").and_then(Value::as_bool).unwrap_or(false)
                && !snap.get("recovery_pending").and_then(Value::as_bool).unwrap_or(false)
                && snap.get("error").is_none_or(Value::is_null);
            self.apply_btn.set_sensitive(can_apply);
            self.restore_btn
                .set_sensitive(connected && managed.contains(&self.id.as_str()));
        } else {
            self.pct_label.set_label("—");
            self.mode_label.set_label("—");
            self.apply_btn.set_sensitive(false);
            self.restore_btn.set_sensitive(false);
        }

        let fans = snap.get("fans").and_then(Value::as_array);
        let mut new_fan_ids: Vec<Option<String>> = vec![None];
        let mut names: Vec<String> = vec!["回転数入力を選択".into()];
        let mut fan_map: HashMap<String, Option<f64>> = HashMap::new();
        if let Some(farr) = fans {
            for f in farr {
                if let Some(fid) = f.get("id").and_then(Value::as_str) {
                    new_fan_ids.push(Some(fid.to_string()));
                    names.push(
                        f.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(fid)
                            .to_string(),
                    );
                    fan_map.insert(fid.to_string(), f.get("rpm").and_then(Value::as_f64));
                }
            }
        }
        if *self.fan_ids.borrow() != new_fan_ids {
            self.syncing.set(true);
            *self.fan_ids.borrow_mut() = new_fan_ids;
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            self.pairing_drop.set_model(Some(&gtk::StringList::new(&refs)));
            let idx = self
                .pairing
                .borrow()
                .as_deref()
                .and_then(|p| self.fan_ids.borrow().iter().position(|x| x.as_deref() == Some(p)))
                .unwrap_or(0);
            self.pairing_drop.set_selected(idx as u32);
            self.syncing.set(false);
        }

        let cur_pairing = self.pairing.borrow().clone();
        let paired_rpm = cur_pairing.as_deref().and_then(|p| fan_map.get(p).copied());
        match (&cur_pairing, paired_rpm) {
            (None, _) => self.rpm_label.set_label("回転数未設定"),
            (Some(_), Some(Some(rpm))) => self.rpm_label.set_label(&format!("{rpm:.0} RPM")),
            (Some(_), _) => self.rpm_label.set_label("— RPM"),
        }

        if *self.history_pairing.borrow() != cur_pairing {
            self.history.borrow_mut().clear();
            *self.history_pairing.borrow_mut() = cur_pairing;
        }
        let now = Instant::now();
        let sample_due = self
            .last_sample_time
            .get()
            .is_none_or(|t| now.duration_since(t).as_secs_f64() >= 0.75);
        if sample_due {
            let mut hist = self.history.borrow_mut();
            hist.push(paired_rpm.flatten());
            if hist.len() > 120 {
                let drop_n = hist.len() - 120;
                hist.drain(0..drop_n);
            }
            self.last_sample_time.set(Some(now));
            self.sparkline.set_values(&hist);
        }

        self.curve_info.remove_css_class("error");
        self.curve_info.remove_css_class("ok");
        if let Some(cb) = snap
            .get("curve_bindings")
            .and_then(|m| m.get(&self.id))
            .filter(|v| !v.is_null())
        {
            let err_opt = cb.get("error").and_then(Value::as_str);
            let is_fault = cb.get("state").and_then(Value::as_str) == Some("fault");
            if err_opt.is_some() || is_fault {
                self.curve_info.set_label(err_opt.unwrap_or("温度保護中"));
                self.curve_info.add_css_class("error");
            } else if let (Some(ic), Some(tp)) = (
                cb.get("input_c").and_then(Value::as_f64),
                cb.get("target_percent").and_then(Value::as_f64),
            ) {
                self.curve_info.set_label(&format!("{ic:.1}°C → {tp:.1}%"));
                self.curve_info.add_css_class("ok");
            } else {
                self.curve_info.set_label("");
            }
            self.curve_info.set_visible(true);
        } else {
            self.curve_info.set_visible(false);
        }
    }
}
