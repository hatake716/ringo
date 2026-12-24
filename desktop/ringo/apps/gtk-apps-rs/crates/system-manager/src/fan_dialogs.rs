//! Curve configuration dialog matching `dialogs.py`.

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use app_common::{make_box, make_label};
use serde_json::{json, Value};

use crate::fan_core::{preset_config, validate_config};
use crate::fan_widgets::CurveEditor;

pub struct CurveDialog;

impl CurveDialog {
    pub fn show(
        parent: &adw::ApplicationWindow,
        config: &Value,
        sensors: &[Value],
        minimum_percent: i64,
        on_save: Rc<dyn Fn(Value)>,
    ) {
        let preset_names: &[&str] = &["静音", "標準", "冷却優先"];
        let mut adjusted = false;
        let init_pts: Vec<[f64; 2]> = config
            .get("points")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| {
                        let pa = p.as_array()?;
                        let t = pa.first()?.as_f64()?;
                        let d = pa.get(1)?.as_f64()?;
                        if d < minimum_percent as f64 {
                            adjusted = true;
                        }
                        Some([t, d.max(minimum_percent as f64)])
                    })
                    .collect()
            })
            .unwrap_or_else(|| vec![[30.0, 50.0f64.max(minimum_percent as f64)], [75.0, 100.0]]);

        let win = adw::Dialog::builder()
            .title("温度カーブ")
            .content_width(780)
            .content_height(720)
            .can_close(true)
            .build();
        win.add_css_class("system-manager");
        win.add_css_class("system-manager-dialog");

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.add_css_class("sm-dialog-header");
        header.set_show_start_title_buttons(false);
        header.set_show_end_title_buttons(false);
        header.set_title_widget(Some(&adw::WindowTitle::new("温度カーブ", "")));
        let save_btn = gtk::Button::with_label("下書きに保存");
        save_btn.add_css_class("suggested-action");
        header.pack_end(&save_btn);
        let cancel_btn = gtk::Button::with_label("キャンセル");
        header.pack_start(&cancel_btn);
        {
            let w_c = win.clone();
            cancel_btn.connect_clicked(move |_| {
                let _ = w_c.close();
            });
        }
        toolbar_view.add_top_bar(&header);

        let body_box = make_box(true, 0, "");
        let error_label = gtk::Label::new(Some(""));
        error_label.set_wrap(true);
        error_label.set_xalign(0.0);
        error_label.set_visible(false);
        error_label.add_css_class("sm-error-banner");
        body_box.append(&error_label);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let content = make_box(true, 14, "sm-page");
        scrolled.set_child(Some(&content));
        body_box.append(&scrolled);
        toolbar_view.set_content(Some(&body_box));

        let form_row = |label: &str, control: &gtk::Widget| -> gtk::Box {
            let row = make_box(false, 12, "");
            row.set_valign(gtk::Align::Center);
            let lbl = make_label(label, "sm-detail", false, false, false);
            lbl.set_hexpand(true);
            row.append(&lbl);
            row.append(control);
            row
        };

        // 1. 基本設定カード
        let basic_card = make_box(true, 10, "sm-card");
        basic_card.append(&make_label("基本設定", "sm-section-title", false, false, false));

        let type_drop = gtk::DropDown::from_strings(&["グラフ", "線形"]);
        let init_type = config.get("type").and_then(Value::as_str).unwrap_or("graph");
        type_drop.set_selected(if init_type == "graph" { 0 } else { 1 });
        basic_card.append(&form_row("タイプ", type_drop.upcast_ref()));

        let lin_info = make_label(
            "線形では最初と最後の点を使用します。保存後、カードの適用で反映します。",
            "sm-caption",
            true,
            false,
            false,
        );
        basic_card.append(&lin_info);

        let preset_controls = make_box(false, 8, "");
        let preset_drop = gtk::DropDown::from_strings(preset_names);
        preset_drop.set_selected(1); // 標準
        let preset_btn = gtk::Button::with_label("読み込む");
        preset_controls.append(&preset_drop);
        preset_controls.append(&preset_btn);
        basic_card.append(&form_row("プリセット", preset_controls.upcast_ref()));

        let mix_drop = gtk::DropDown::from_strings(&["最大", "平均", "最小"]);
        let init_mix = config.get("mix").and_then(Value::as_str).unwrap_or("max");
        mix_drop.set_selected(match init_mix {
            "avg" => 1,
            "min" => 2,
            _ => 0,
        });
        basic_card.append(&form_row("温度のまとめ方", mix_drop.upcast_ref()));

        let cap_init = config
            .get("max_percent")
            .and_then(Value::as_f64)
            .unwrap_or(100.0)
            .max(minimum_percent as f64);
        let max_spin = gtk::SpinButton::with_range(minimum_percent as f64, 100.0, 1.0);
        max_spin.set_value(cap_init);
        max_spin.set_digits(1);
        basic_card.append(&form_row("最大出力 (%)", max_spin.upcast_ref()));

        let mut gen_text = format!("最低出力 {minimum_percent}%。保存後、カードの適用で反映します。");
        if adjusted {
            gen_text.push_str(" 最低出力未満の点を補正した編集案です。");
        }
        basic_card.append(&make_label(&gen_text, "sm-caption", true, false, false));
        basic_card.append(&make_label(
            "高温・センサー異常時は、この上限にかかわらず100%で動かします。",
            "sm-caption",
            true,
            false,
            false,
        ));
        content.append(&basic_card);

        // 2. 温度センサーカード
        let sensor_card = make_box(true, 8, "sm-card");
        sensor_card.append(&make_label("温度センサー", "sm-section-title", false, false, false));
        let cfg_sources: Vec<String> = config
            .get("sources")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let mut seen = HashSet::new();
        let mut ordered_ids = Vec::new();
        for sid in &cfg_sources {
            if seen.insert(sid.clone()) {
                ordered_ids.push(sid.clone());
            }
        }
        for s in sensors {
            if let Some(sid) = s.get("id").and_then(Value::as_str) {
                if seen.insert(sid.to_string()) {
                    ordered_ids.push(sid.to_string());
                }
            }
        }

        let mut sensor_checks: BTreeMap<String, gtk::CheckButton> = BTreeMap::new();
        for sid in &ordered_ids {
            let s_info = sensors
                .iter()
                .find(|s| s.get("id").and_then(Value::as_str) == Some(sid.as_str()));
            let lbl = if let Some(si) = s_info {
                let name = si.get("name").and_then(Value::as_str).unwrap_or(sid);
                match si.get("c").and_then(Value::as_f64).filter(|v| v.is_finite()) {
                    Some(c) => format!("{name} {c:.1}°C"),
                    None => format!("{name} —°C"),
                }
            } else {
                format!("未検出 · {sid}")
            };
            let check = gtk::CheckButton::with_label(&lbl);
            check.set_tooltip_text(Some(sid));
            if cfg_sources.contains(sid) {
                check.set_active(true);
            }
            sensor_card.append(&check);
            sensor_checks.insert(sid.clone(), check);
        }
        content.append(&sensor_card);

        // 3. カーブ編集カード
        let curve_card = make_box(true, 10, "sm-card");
        curve_card.append(&make_label("カーブ編集", "sm-section-title", false, false, false));
        let editor = CurveEditor::new(Some(init_pts), minimum_percent);
        curve_card.append(&editor.widget);
        content.append(&curve_card);

        // 4. 高度な設定カード
        let adv_card = make_box(true, 10, "sm-card");
        adv_card.append(&make_label("高度な設定", "sm-section-title", false, false, false));

        let make_spin = |title: &str, key: &str, def: f64, lo: f64, hi: f64| {
            let sp = gtk::SpinButton::with_range(lo, hi, 1.0);
            sp.set_digits(1);
            sp.set_value(config.get(key).and_then(Value::as_f64).unwrap_or(def));
            adv_card.append(&form_row(title, sp.upcast_ref()));
            sp
        };
        let hyst_spin = make_spin("温度の変化幅 (°C)", "hysteresis", 2.0, 0.0, 10.0);
        let rise_spin = make_spin("上昇を待つ時間 (秒)", "rise_delay", 2.0, 0.0, 30.0);
        let fall_spin = make_spin("下降を待つ時間 (秒)", "fall_delay", 5.0, 0.0, 30.0);
        let up_spin = make_spin("増速の上限 (%/秒)", "step_up", 25.0, 0.1, 100.0);
        let down_spin = make_spin("減速の上限 (%/秒)", "step_down", 8.0, 0.1, 100.0);
        content.append(&adv_card);

        {
            let ed = editor.clone();
            max_spin.connect_value_changed(move |s| {
                let cap = s.value();
                let mut clamped: Vec<[f64; 2]> =
                    ed.get_points().into_iter().map(|[t, d]| [t, d.min(cap)]).collect();
                for i in 1..clamped.len() {
                    if clamped[i][1] < clamped[i - 1][1] {
                        clamped[i][1] = clamped[i - 1][1];
                    }
                }
                let _ = ed.set_points(clamped);
            });
        }

        {
            let ed = editor.clone();
            let pd = preset_drop.clone();
            let td = type_drop.clone();
            let ms = max_spin.clone();
            let hs = hyst_spin.clone();
            let rs = rise_spin.clone();
            let fs = fall_spin.clone();
            let us = up_spin.clone();
            let ds = down_spin.clone();
            preset_btn.connect_clicked(move |_| {
                let idx = pd.selected() as usize;
                let Some(pname) = preset_names.get(idx) else {
                    return;
                };
                let Some(p) = preset_config(pname) else {
                    return;
                };
                ms.set_value(p.max_percent);
                let pts: Vec<[f64; 2]> = p
                    .points
                    .into_iter()
                    .map(|[t, d]| [t, d.max(minimum_percent as f64)])
                    .collect();
                let _ = ed.set_points(pts);
                td.set_selected(if p.kind == "graph" { 0 } else { 1 });
                hs.set_value(p.hysteresis);
                rs.set_value(p.rise_delay);
                fs.set_value(p.fall_delay);
                us.set_value(p.step_up);
                ds.set_value(p.step_down);
            });
        }

        {
            let ed = editor.clone();
            let win_c = win.clone();
            let err_c = error_label.clone();
            let td = type_drop.clone();
            let md = mix_drop.clone();
            let ms = max_spin.clone();
            let hs = hyst_spin.clone();
            let rs = rise_spin.clone();
            let fs = fall_spin.clone();
            let us = up_spin.clone();
            let ds = down_spin.clone();
            save_btn.connect_clicked(move |_| {
                let new_type = if td.selected() == 0 { "graph" } else { "linear" };
                let sources: Vec<String> = sensor_checks
                    .iter()
                    .filter(|(_, chk)| chk.is_active())
                    .map(|(sid, _)| sid.clone())
                    .collect();
                let new_mix = match md.selected() {
                    1 => "avg",
                    2 => "min",
                    _ => "max",
                };
                let mut pts = ed.get_points();
                if new_type == "linear" && pts.len() >= 2 {
                    pts = vec![pts[0], *pts.last().unwrap()];
                }
                let candidate = json!({
                    "type": new_type,
                    "sources": sources,
                    "mix": new_mix,
                    "points": pts,
                    "max_percent": ms.value(),
                    "hysteresis": hs.value(),
                    "rise_delay": rs.value(),
                    "fall_delay": fs.value(),
                    "step_up": us.value(),
                    "step_down": ds.value(),
                });
                match validate_config(&candidate, minimum_percent) {
                    Ok(canonical) => {
                        on_save(canonical.to_value());
                        let _ = win_c.close();
                    }
                    Err(e) => {
                        err_c.set_label(&format!("保存できません: {e}"));
                        err_c.set_visible(true);
                    }
                }
            });
        }

        win.set_child(Some(&toolbar_view));
        win.present(Some(parent));
    }
}
