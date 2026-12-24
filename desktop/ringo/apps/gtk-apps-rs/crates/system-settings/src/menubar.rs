//! Menu Bar & Notch settings page (`control-center` / aliased as `menubar` and `notch`).
//!
//! Keeps the standard Menu Bar clock/battery groups at the top and integrates all
//! Notch (`notch@ringo.local` / `~/.config/notchnux/config.json`) settings below,
//! synchronized live with `ringo-shell-ui` and the standalone `--notch-prefs` window.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use glib::clone;

use crate::helpers;
use crate::notch_config::{
    self, BlurConfig, NotchConfigStore, WallpaperConfig, BLUR_PRESETS, BLUR_RADIUS_MAX,
    BLUR_RADIUS_MIN, ENHANCE_CONTRAST_RANGE, ENHANCE_SATURATION_RANGE, ENHANCE_SHARPEN_RANGE,
    FEATURE_DEFS, TAB_DEFS,
};

const INTERFACE_SCHEMA: &str = "org.gnome.desktop.interface";
const CLOCK_FORMAT_CHOICES: &[(&str, &str)] = &[("24h", "24 時間制"), ("12h", "12 時間制")];

fn markup(text: &str) -> String {
    glib::markup_escape_text(text).into()
}

fn remove_source_if_present(id: glib::SourceId) {
    if let Some(src) = glib::MainContext::default().find_source_by_id(&id) {
        src.destroy();
    }
}

fn build_clock_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings(INTERFACE_SCHEMA)?;
    let group = adw::PreferencesGroup::builder()
        .title("時計")
        .description("対応アプリ向けの時計表記設定です（Ringo 上部バーの時計は 24 時間制・曜日付きで固定表示されます）")
        .build();

    let format_labels: Vec<&str> = CLOCK_FORMAT_CHOICES.iter().map(|(_, l)| *l).collect();
    let format_row = adw::ComboRow::builder().title("時刻の表記").build();
    format_row.set_model(Some(&gtk::StringList::new(&format_labels)));
    let cur = settings.string("clock-format");
    if let Some(pos) = CLOCK_FORMAT_CHOICES
        .iter()
        .position(|(v, _)| *v == cur.as_str())
    {
        format_row.set_selected(pos as u32);
    }
    let settings_sel = settings.clone();
    format_row.connect_selected_notify(move |combo| {
        if let Some(&(val, _)) = CLOCK_FORMAT_CHOICES.get(combo.selected() as usize) {
            let _ = settings_sel.set_string("clock-format", val);
        }
    });
    let format_weak = format_row.downgrade();
    settings.connect_changed(Some("clock-format"), move |s, k| {
        let Some(combo) = format_weak.upgrade() else {
            return;
        };
        let val = s.string(k);
        if let Some(pos) = CLOCK_FORMAT_CHOICES
            .iter()
            .position(|(v, _)| *v == val.as_str())
        {
            let pos_u32 = pos as u32;
            if combo.selected() != pos_u32 {
                combo.set_selected(pos_u32);
            }
        }
    });
    group.add(&format_row);

    let show_sec = adw::SwitchRow::builder().title("秒を表示").build();
    settings
        .bind("clock-show-seconds", &show_sec, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&show_sec);

    let show_wd = adw::SwitchRow::builder().title("曜日を表示").build();
    settings
        .bind("clock-show-weekday", &show_wd, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&show_wd);

    Some(group)
}

fn build_status_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings(INTERFACE_SCHEMA)?;
    let group = adw::PreferencesGroup::builder()
        .title("状態")
        .description("対応アプリ向けのバッテリー残量表示設定です（ノッチ上の表示は下の「ノッチにバッテリーを表示」で切り替えます）")
        .build();

    let bat_pct = adw::SwitchRow::builder()
        .title("バッテリー残量を数字で表示")
        .build();
    settings
        .bind("show-battery-percentage", &bat_pct, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&bat_pct);

    Some(group)
}

fn build_blur_group(page: &adw::PreferencesPage, config: &Rc<RefCell<NotchConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチ：ガラスとぼかし")
        .description("閉じたノッチとダッシュボードの背景ぼかしスタイルや強度を設定します。")
        .build();

    let blur: BlurConfig = config.borrow().blur();

    let enable_row = adw::SwitchRow::builder()
        .title("背景をぼかす")
        .active(blur.enabled)
        .build();
    {
        let cfg = config.clone();
        enable_row.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut().update_blur(|b| b.enabled = on);
        });
    }
    grp.add(&enable_row);

    let preset_labels: Vec<&str> = BLUR_PRESETS.iter().map(|p| p.label).collect();
    let model = gtk::StringList::new(&preset_labels);
    let sel_idx = BLUR_PRESETS
        .iter()
        .position(|p| p.id == blur.preset)
        .unwrap_or(0) as u32;

    let preset_row = adw::ComboRow::builder()
        .title("ガラスのスタイル")
        .model(&model)
        .selected(sel_idx)
        .build();

    let col_spin = adw::SpinRow::with_range(BLUR_RADIUS_MIN as f64, BLUR_RADIUS_MAX as f64, 1.0);
    col_spin.set_title("閉じたときのぼかし強度");
    col_spin.set_digits(0);
    col_spin.set_value(blur.collapsed_radius as f64);

    let exp_spin = adw::SpinRow::with_range(BLUR_RADIUS_MIN as f64, BLUR_RADIUS_MAX as f64, 1.0);
    exp_spin.set_title("開いたときのぼかし強度");
    exp_spin.set_digits(0);
    exp_spin.set_value(blur.expanded_radius as f64);

    let syncing = Rc::new(Cell::new(false));
    {
        let cfg = config.clone();
        let cs = col_spin.clone();
        let es = exp_spin.clone();
        let syncing = syncing.clone();
        preset_row.connect_selected_notify(move |r| {
            let idx = r.selected() as usize;
            if let Some(p) = BLUR_PRESETS.get(idx) {
                cfg.borrow_mut().update_blur(|b| {
                    b.preset = p.id.to_string();
                    b.collapsed_radius = p.collapsed_radius;
                    b.expanded_radius = p.expanded_radius;
                });
                syncing.set(true);
                cs.set_value(p.collapsed_radius as f64);
                es.set_value(p.expanded_radius as f64);
                syncing.set(false);
            }
        });
    }
    {
        let cfg = config.clone();
        let syncing = syncing.clone();
        col_spin.connect_value_notify(move |r| {
            if syncing.get() {
                return;
            }
            let v = r.value().round() as i32;
            cfg.borrow_mut().update_blur(|b| b.collapsed_radius = v);
        });
    }
    {
        let cfg = config.clone();
        exp_spin.connect_value_notify(move |r| {
            if syncing.get() {
                return;
            }
            let v = r.value().round() as i32;
            cfg.borrow_mut().update_blur(|b| b.expanded_radius = v);
        });
    }

    grp.add(&preset_row);
    grp.add(&col_spin);
    grp.add(&exp_spin);
    page.add(&grp);
}

fn build_monitor_group(page: &adw::PreferencesPage, config: &Rc<RefCell<NotchConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチ：表示先")
        .description("ノッチを表示するモニターを選びます。")
        .build();

    let mut keys = vec!["primary".to_string(), "all".to_string()];
    let mut labels = vec!["メインモニター".to_string(), "すべてのモニター".to_string()];

    if let Some(display) = gtk::gdk::Display::default() {
        let monitors = display.monitors();
        for i in 0..monitors.n_items() {
            let desc = monitors
                .item(i)
                .and_then(|o| o.downcast::<gtk::gdk::Monitor>().ok())
                .and_then(|m| m.connector().map(|c| c.to_string()))
                .unwrap_or_else(|| format!("モニター {}", i + 1));
            keys.push(i.to_string());
            labels.push(format!("{} ({desc})", i + 1));
        }
    }

    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&refs);
    let current = config.borrow().display_monitor();
    let sel_idx = keys.iter().position(|k| k == &current).unwrap_or(0) as u32;

    let row = adw::ComboRow::builder()
        .title("表示するモニター")
        .model(&model)
        .selected(sel_idx)
        .build();
    let cfg = config.clone();
    row.connect_selected_notify(move |r| {
        let idx = r.selected() as usize;
        if let Some(val) = keys.get(idx) {
            cfg.borrow_mut().set_display_monitor(val);
        }
    });
    grp.add(&row);
    page.add(&grp);
}

fn build_tabs_group(page: &adw::PreferencesPage, config: &Rc<RefCell<NotchConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチ：ダッシュボードのタブ")
        .description("表示の切り替えやドラッグ（または上下ボタン）でタブの順序を変更できます。")
        .build();

    let order = config.borrow().tab_order();
    let mut rows = Vec::new();
    for (index, tab_id) in order.iter().enumerate() {
        let Some(def) = TAB_DEFS.iter().find(|def| def.id == tab_id) else {
            continue;
        };
        let id = def.id;
        let row = adw::ActionRow::builder()
            .name(id)
            .title(markup(def.label))
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("list-drag-handle-symbolic"));
        row.add_prefix(&gtk::Image::from_icon_name(def.icon));

        let drag = gtk::DragSource::builder()
            .actions(gtk::gdk::DragAction::MOVE)
            .build();
        drag.connect_prepare(move |_, _, _| {
            Some(gtk::gdk::ContentProvider::for_value(&id.to_value()))
        });
        row.add_controller(drag);

        let up = gtk::Button::from_icon_name("go-up-symbolic");
        let down = gtk::Button::from_icon_name("go-down-symbolic");
        for button in [&up, &down] {
            button.add_css_class("flat");
            button.set_valign(gtk::Align::Center);
            row.add_suffix(button);
        }
        up.set_sensitive(index > 0);
        down.set_sensitive(index + 1 < order.len());

        let switch = gtk::Switch::builder()
            .active(config.borrow().is_tab_enabled(id))
            .valign(gtk::Align::Center)
            .build();
        let cfg = config.clone();
        switch.connect_state_set(move |_, state| {
            cfg.borrow_mut().set_tab_enabled(id, state);
            glib::Propagation::Proceed
        });
        row.add_suffix(&switch);
        grp.add(&row);
        rows.push((id, row, up, down));
    }
    page.add(&grp);

    let Some(list) = rows
        .first()
        .and_then(|(_, row, _, _)| row.parent())
        .and_downcast::<gtk::ListBox>()
    else {
        return;
    };
    let sort_order = Rc::new(RefCell::new(order));
    let current_order = sort_order.clone();
    list.set_sort_func(move |a, b| {
        let order = current_order.borrow();
        let position = |row: &gtk::ListBoxRow| {
            let id = row.widget_name();
            order.iter().position(|tab| tab == id.as_str())
        };
        position(a).cmp(&position(b)).into()
    });

    let move_tab = {
        let list = list.downgrade();
        let config = config.clone();
        let buttons: Vec<_> = rows
            .iter()
            .map(|(id, _, up, down)| (*id, up.downgrade(), down.downgrade()))
            .collect();
        Rc::new(move |id: &str, destination: i32| {
            let Some(list) = list.upgrade() else {
                return false;
            };
            let mut order = config.borrow().tab_order();
            let Some(from) = order.iter().position(|tab| tab == id) else {
                return false;
            };
            let Ok(to) = usize::try_from(destination) else {
                return false;
            };
            if to >= order.len() || from == to {
                return false;
            }
            let Some(row) = list.row_at_index(from as i32) else {
                return false;
            };
            let moved = order.remove(from);
            order.insert(to, moved);
            config.borrow_mut().set_tab_order(&order);
            for (btn_id, up, down) in &buttons {
                if let (Some(up), Some(down)) = (up.upgrade(), down.upgrade()) {
                    up.set_sensitive(order.first().is_some_and(|first| first != btn_id));
                    down.set_sensitive(order.last().is_some_and(|last| last != btn_id));
                }
            }
            *sort_order.borrow_mut() = order;
            row.changed();
            true
        })
    };

    for (id, row, up, down) in rows {
        for (button, offset) in [(up, -1), (down, 1)] {
            let row = row.downgrade();
            let move_tab = move_tab.clone();
            button.connect_clicked(move |_| {
                if let Some(row) = row.upgrade() {
                    move_tab(id, row.index() + offset);
                }
            });
        }

        let target = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
        let target_row = row.downgrade();
        let move_tab = move_tab.clone();
        target.connect_drop(move |_, value, _, _| match (target_row.upgrade(), value.get::<String>())
        {
            (Some(row), Ok(source)) => move_tab(&source, row.index()),
            _ => false,
        });
        row.add_controller(target);
    }
}

fn build_features_group(page: &adw::PreferencesPage, config: &Rc<RefCell<NotchConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチ：機能とパネル連携")
        .description("ノッチ上の各種表示やトレイミラー、上部バーの非表示を切り替えます。")
        .build();

    for f in FEATURE_DEFS {
        let row = adw::SwitchRow::builder()
            .title(markup(f.label))
            .subtitle(markup(f.description))
            .active(config.borrow().is_feature_enabled(f.id))
            .build();
        let cfg = config.clone();
        let fid = f.id;
        row.connect_active_notify(move |r| {
            cfg.borrow_mut().set_feature_enabled(fid, r.is_active());
        });
        grp.add(&row);
    }

    page.add(&grp);
}

fn build_tray_mirror_group(page: &adw::PreferencesPage, config: &Rc<RefCell<NotchConfigStore>>) {
    let items = config.borrow().tray_mirror_items();
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチに表示するトレイ項目")
        .description("コントロールタブに表示するトレイアイコンを選びます。")
        .build();

    if items.is_empty() {
        let info = adw::ActionRow::builder()
            .title("表示可能なトレイ項目がまだありません")
            .subtitle("「上部バーのインジケーターをノッチに表示」を有効にし、コントロールタブを一度開くと項目が表示されます。")
            .build();
        grp.add(&info);
    } else {
        for item in items {
            let row = adw::SwitchRow::builder()
                .title(markup(&item.label))
                .active(config.borrow().is_tray_mirror_enabled(&item.id))
                .build();
            let cfg = config.clone();
            let id = item.id.clone();
            row.connect_active_notify(move |r| {
                cfg.borrow_mut().set_tray_mirror_enabled(&id, r.is_active());
            });
            grp.add(&row);
        }
    }
    page.add(&grp);
}

#[allow(clippy::too_many_arguments)]
fn add_debounced_range_row_tracked<F: Fn(&mut WallpaperConfig, f64) + 'static>(
    grp: &adw::PreferencesGroup,
    title: &str,
    range: (f64, f64),
    step: f64,
    initial: f64,
    config: &Rc<RefCell<NotchConfigStore>>,
    slider_slots: &Rc<RefCell<Vec<Rc<RefCell<Option<glib::SourceId>>>>>>,
    setter: F,
) {
    let row = adw::ActionRow::builder().title(markup(title)).build();
    let range_tip = format!("範囲: {:.2} 〜 {:.2}", range.0, range.1);
    let adj = gtk::Adjustment::new(initial, range.0, range.1, step, step * 5.0, 0.0);

    let scale = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&adj));
    helpers::disable_scale_scroll(&scale);
    scale.set_draw_value(false);
    scale.set_digits(2);
    scale.set_hexpand(false);
    scale.set_size_request(132, -1);
    scale.set_valign(gtk::Align::Center);
    scale.set_tooltip_text(Some(&range_tip));
    scale.add_css_class("settings-range-scale");

    let spin = gtk::SpinButton::new(Some(&adj), step, 2);
    spin.set_numeric(true);
    spin.set_width_chars(4);
    spin.set_max_width_chars(5);
    spin.set_valign(gtk::Align::Center);
    spin.set_tooltip_text(Some(&range_tip));
    spin.add_css_class("settings-range-spin");

    let debounce_slot: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    slider_slots.borrow_mut().push(debounce_slot.clone());
    let setter_rc = Rc::new(setter);
    let cfg = config.clone();
    adj.connect_value_changed(move |a| {
        if let Some(id) = debounce_slot.borrow_mut().take() {
            remove_source_if_present(id);
        }
        let val = a.value();
        let cfg2 = cfg.clone();
        let set2 = setter_rc.clone();
        let slot2 = debounce_slot.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(350), move || {
            *slot2.borrow_mut() = None;
            cfg2.borrow_mut().update_wallpaper(|w| set2(w, val));
        });
        *debounce_slot.borrow_mut() = Some(id);
    });

    let controls = app_common::make_box(false, 8, "settings-range-controls");
    controls.set_valign(gtk::Align::Center);
    controls.append(&scale);
    controls.append(&spin);
    row.add_suffix(&controls);
    grp.add(&row);
}

fn build_wallpaper_group(
    page: &adw::PreferencesPage,
    root: &gtk::Box,
    config: &Rc<RefCell<NotchConfigStore>>,
    slider_slots: &Rc<RefCell<Vec<Rc<RefCell<Option<glib::SourceId>>>>>>,
) {
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチ：壁紙と画質調整")
        .description("壁紙の自動切り替えと画質調整を設定します。")
        .build();

    let wp = config.borrow().wallpaper();

    let folder_row = adw::ActionRow::builder()
        .title("壁紙フォルダー")
        .subtitle(markup(&if wp.folder.is_empty() {
            "未設定".to_string()
        } else {
            wp.folder.clone()
        }))
        .build();
    let choose_btn = gtk::Button::builder()
        .label("選択…")
        .valign(gtk::Align::Center)
        .build();
    {
        let cfg = config.clone();
        let fr = folder_row.clone();
        let root_weak = root.downgrade();
        choose_btn.connect_clicked(move |_| {
            let parent = root_weak
                .upgrade()
                .and_then(|w| w.root())
                .and_downcast::<gtk::Window>();
            let dialog = gtk::FileDialog::builder()
                .title("壁紙フォルダーを選択")
                .modal(true)
                .build();
            let cfg2 = cfg.clone();
            let fr2 = fr.clone();
            dialog.select_folder(parent.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(p) = file.path() {
                        let ps = p.to_string_lossy().into_owned();
                        cfg2.borrow_mut().update_wallpaper(|w| w.folder = ps.clone());
                        fr2.set_subtitle(&markup(&ps));
                    }
                }
            });
        });
    }
    folder_row.add_suffix(&choose_btn);
    grp.add(&folder_row);

    let rot_sw = adw::SwitchRow::builder()
        .title("壁紙を自動で切り替える")
        .active(wp.rotation_enabled)
        .build();
    {
        let cfg = config.clone();
        rot_sw.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut()
                .update_wallpaper(|w| w.rotation_enabled = on);
        });
    }
    grp.add(&rot_sw);

    let int_spin = adw::SpinRow::with_range(5.0, 86400.0, 15.0);
    int_spin.set_title("切り替え間隔（秒）");
    int_spin.set_digits(0);
    int_spin.set_value(wp.interval_sec as f64);
    {
        let cfg = config.clone();
        int_spin.connect_value_notify(move |r| {
            let v = r.value().round() as i32;
            cfg.borrow_mut().update_wallpaper(|w| w.interval_sec = v);
        });
    }
    grp.add(&int_spin);

    let order_model = gtk::StringList::new(&["順番", "ランダム"]);
    let order_row = adw::ComboRow::builder()
        .title("切り替え順")
        .model(&order_model)
        .selected(if wp.order == "random" { 1 } else { 0 })
        .build();
    {
        let cfg = config.clone();
        order_row.connect_selected_notify(move |r| {
            let ord = if r.selected() == 1 {
                "random"
            } else {
                "sequential"
            };
            cfg.borrow_mut()
                .update_wallpaper(|w| w.order = ord.to_string());
        });
    }
    grp.add(&order_row);

    let auto_land = adw::SwitchRow::builder()
        .title("縦長の壁紙を横向きに回転")
        .active(wp.auto_landscape)
        .build();
    {
        let cfg = config.clone();
        auto_land.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut()
                .update_wallpaper(|w| w.auto_landscape = on);
        });
    }
    grp.add(&auto_land);

    let pause_bat = adw::SwitchRow::builder()
        .title("バッテリー使用中は切り替えを一時停止")
        .active(wp.pause_on_battery)
        .build();
    {
        let cfg = config.clone();
        pause_bat.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut()
                .update_wallpaper(|w| w.pause_on_battery = on);
        });
    }
    grp.add(&pause_bat);

    let pause_fs = adw::SwitchRow::builder()
        .title("全画面表示中は切り替えを一時停止")
        .active(wp.pause_on_fullscreen)
        .build();
    {
        let cfg = config.clone();
        pause_fs.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut()
                .update_wallpaper(|w| w.pause_on_fullscreen = on);
        });
    }
    grp.add(&pause_fs);

    let enh_sw = adw::SwitchRow::builder()
        .title("画像の鮮明さと色味を調整")
        .active(wp.enhance)
        .build();
    {
        let cfg = config.clone();
        enh_sw.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut().update_wallpaper(|w| w.enhance = on);
        });
    }
    grp.add(&enh_sw);

    let enh_mode_model = gtk::StringList::new(&["自動", "手動"]);
    let enh_mode = adw::ComboRow::builder()
        .title("画質調整モード")
        .model(&enh_mode_model)
        .selected(if wp.enhance_mode == "manual" { 1 } else { 0 })
        .build();
    {
        let cfg = config.clone();
        enh_mode.connect_selected_notify(move |r| {
            let mode = if r.selected() == 1 { "manual" } else { "auto" };
            cfg.borrow_mut()
                .update_wallpaper(|w| w.enhance_mode = mode.to_string());
        });
    }
    grp.add(&enh_mode);

    add_debounced_range_row_tracked(
        &grp,
        "シャープネス",
        ENHANCE_SHARPEN_RANGE,
        0.05,
        wp.enhance_sharpen,
        config,
        slider_slots,
        |w, v| w.enhance_sharpen = v,
    );
    add_debounced_range_row_tracked(
        &grp,
        "コントラスト",
        ENHANCE_CONTRAST_RANGE,
        0.02,
        wp.enhance_contrast,
        config,
        slider_slots,
        |w, v| w.enhance_contrast = v,
    );
    add_debounced_range_row_tracked(
        &grp,
        "彩度",
        ENHANCE_SATURATION_RANGE,
        0.02,
        wp.enhance_saturation,
        config,
        slider_slots,
        |w, v| w.enhance_saturation = v,
    );

    page.add(&grp);
}

fn build_shelf_group(page: &adw::PreferencesPage) {
    let dir_str = notch_config::shelf_dir().to_string_lossy().into_owned();
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチ：シェルフ")
        .description(markup(&dir_str))
        .build();

    let open_row = adw::ActionRow::builder()
        .title("シェルフのフォルダーを開く")
        .build();
    let open_btn = gtk::Button::builder()
        .label("開く")
        .valign(gtk::Align::Center)
        .build();
    open_btn.connect_clicked(|_| notch_config::open_shelf_dir());
    open_row.add_suffix(&open_btn);
    grp.add(&open_row);

    let clear_row = adw::ActionRow::builder()
        .title("一時保管ファイルをすべて消去")
        .build();
    let clear_btn = gtk::Button::builder()
        .label("消去")
        .valign(gtk::Align::Center)
        .build();
    clear_btn.add_css_class("destructive-action");
    clear_btn.connect_clicked(|_| notch_config::clear_shelf_dir());
    clear_row.add_suffix(&clear_btn);
    grp.add(&clear_row);

    page.add(&grp);
}

fn build_about_group(
    page: &adw::PreferencesPage,
    config: &Rc<RefCell<NotchConfigStore>>,
    on_reset: Rc<dyn Fn()>,
) {
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチについて")
        .build();

    let ver = adw::ActionRow::builder()
        .title("バージョン")
        .subtitle("1.3.0 (Rust)")
        .build();
    grp.add(&ver);

    let reset_row = adw::ActionRow::builder()
        .title("設定を初期値に戻す")
        .build();
    let reset_btn = gtk::Button::builder()
        .label("リセット")
        .valign(gtk::Align::Center)
        .build();
    reset_btn.add_css_class("destructive-action");
    {
        let cfg = config.clone();
        reset_btn.connect_clicked(move |_| {
            cfg.borrow_mut().reset_to_defaults();
            on_reset();
        });
    }
    reset_row.add_suffix(&reset_btn);
    grp.add(&reset_row);

    page.add(&grp);
}

fn cancel_slider_slots(slots: &Rc<RefCell<Vec<Rc<RefCell<Option<glib::SourceId>>>>>>) {
    for slot in slots.borrow_mut().drain(..) {
        if let Some(id) = slot.borrow_mut().take() {
            remove_source_if_present(id);
        }
    }
}

/// Build the combined Menu Bar & Notch settings page.
pub fn build_menubar_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page_holder: Rc<RefCell<Option<adw::PreferencesPage>>> = Rc::new(RefCell::new(None));
    let config = Rc::new(RefCell::new(NotchConfigStore::new()));
    let slider_slots: Rc<RefCell<Vec<Rc<RefCell<Option<glib::SourceId>>>>>> =
        Rc::new(RefCell::new(Vec::new()));
    let reload_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));

    let rebuild_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let rebuild: Rc<dyn Fn()> = {
        let root_weak = root.downgrade();
        let page_holder = page_holder.clone();
        let config = config.clone();
        let slider_slots = slider_slots.clone();
        let rebuild_slot = rebuild_slot.clone();
        Rc::new(move || {
            let Some(root) = root_weak.upgrade() else {
                return;
            };
            cancel_slider_slots(&slider_slots);
            if let Some(old) = page_holder.borrow_mut().take() {
                root.remove(&old);
            }

            let page = adw::PreferencesPage::new();
            page.set_vexpand(true);

            if let Some(clock) = build_clock_group() {
                page.add(&clock);
            }
            if let Some(status) = build_status_group() {
                page.add(&status);
            }

            build_blur_group(&page, &config);
            build_monitor_group(&page, &config);
            build_tabs_group(&page, &config);
            build_features_group(&page, &config);
            build_tray_mirror_group(&page, &config);
            build_wallpaper_group(&page, &root, &config, &slider_slots);
            build_shelf_group(&page);

            let reset_cb: Rc<dyn Fn()> = {
                let rs = rebuild_slot.clone();
                Rc::new(move || {
                    if let Some(ref f) = *rs.borrow() {
                        f();
                    }
                })
            };
            build_about_group(&page, &config, reset_cb);

            root.append(&page);
            *page_holder.borrow_mut() = Some(page);
        })
    };
    *rebuild_slot.borrow_mut() = Some(rebuild.clone());
    rebuild();

    // Live-sync changes made externally (e.g. from `--notch-prefs` or `ringo-shell-ui`).
    let cfg_file = gio::File::for_path(config.borrow().path());
    let monitor = cfg_file
        .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        .ok();
    if let Some(ref mon) = monitor {
        let cfg_watch = config.clone();
        let rebuild_watch = rebuild.clone();
        let timer_slot = reload_timer.clone();
        mon.connect_changed(move |_, _, _, event| {
            let relevant = matches!(
                event,
                gio::FileMonitorEvent::Changed
                    | gio::FileMonitorEvent::ChangesDoneHint
                    | gio::FileMonitorEvent::Created
                    | gio::FileMonitorEvent::MovedIn
            );
            if !relevant {
                return;
            }
            if let Some(id) = timer_slot.borrow_mut().take() {
                remove_source_if_present(id);
            }
            let cfg2 = cfg_watch.clone();
            let rb2 = rebuild_watch.clone();
            let slot2 = timer_slot.clone();
            let id = glib::timeout_add_local_once(Duration::from_millis(150), move || {
                *slot2.borrow_mut() = None;
                let fresh = NotchConfigStore::new();
                let changed = fresh.raw() != cfg2.borrow().raw();
                if changed {
                    *cfg2.borrow_mut() = fresh;
                    rb2();
                }
            });
            *timer_slot.borrow_mut() = Some(id);
        });
    }

    let monitor_holder = Rc::new(RefCell::new(monitor));
    let slider_cleanup = slider_slots;
    let timer_cleanup = reload_timer;
    root.connect_unrealize(clone!(
        #[strong]
        monitor_holder,
        move |_| {
            if let Some(mon) = monitor_holder.borrow_mut().take() {
                mon.cancel();
            }
            if let Some(id) = timer_cleanup.borrow_mut().take() {
                remove_source_if_present(id);
            }
            cancel_slider_slots(&slider_cleanup);
        }
    ));

    root
}
