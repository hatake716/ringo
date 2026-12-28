//! Menu Bar, Weather Forecast Location & Notch settings page
//! (`control-center` / aliased as `menubar` and `notch`).
//!
//! Synchronizes Menu Bar tint/auto-hide, shared Open-Meteo weather region
//! (`~/.config/notchnux/config.json::weatherLocation`), and all Notch dashboard
//! settings live with `ringo-shell-ui` and the standalone `--notch-prefs` window.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use glib::clone;

use crate::helpers;
use crate::notch_config::{
    format_location_summary, open_meteo_geocoding_url, parse_geocoding_response,
    preset_index_for, BlurConfig, NotchConfigStore, WeatherSearchResult, BLUR_PRESETS,
    BLUR_RADIUS_MAX, BLUR_RADIUS_MIN, FEATURE_DEFS, TAB_DEFS, WEATHER_PRESETS,
};

const LIQUID_GLASS_SCHEMA: &str = "org.ringo.shell.extensions.liquid-glass";
const TOP_BAR_TINT_KEY: &str = "top-bar-tint-strength";

const TOPBAR_FEATURE_IDS: &[&str] = &[
    "hideShellDateMenu",
    "hidePanel",
    "reclaimSpace",
    "autoHideWithPanel",
    "topScroll",
];
const WEATHER_FEATURE_IDS: &[&str] = &["weatherAutoRefresh"];
const NOTCH_FEATURE_IDS: &[&str] = &[
    "showDateOnPill",
    "showBattery",
    "showPrivacy",
    "pillMarquee",
    "calendarSync",
    "notifPeek",
    "showPowerButton",
];

fn markup(text: &str) -> String {
    glib::markup_escape_text(text).into()
}

fn remove_source_if_present(id: glib::SourceId) {
    if let Some(src) = glib::MainContext::default().find_source_by_id(&id) {
        src.destroy();
    }
}

fn add_feature_switch_row(
    grp: &adw::PreferencesGroup,
    config: &Rc<RefCell<NotchConfigStore>>,
    feature_id: &str,
) -> Option<adw::SwitchRow> {
    let f = FEATURE_DEFS.iter().find(|f| f.id == feature_id)?;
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
    Some(row)
}

fn build_topbar_group(page: &adw::PreferencesPage, config: &Rc<RefCell<NotchConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title("メニューバー")
        .description("28px 上部バーと画面上端の挙動・透明度を設定します。")
        .build();

    if let Some(settings) = helpers::try_settings(LIQUID_GLASS_SCHEMA) {
        if settings
            .settings_schema()
            .is_some_and(|s| s.has_key(TOP_BAR_TINT_KEY))
        {
            let tint_row = adw::SpinRow::with_range(0.0, 1.0, 0.05);
            tint_row.set_title("上部バーの透明度（色合いの強さ）");
            tint_row.set_subtitle("0.00 で透明、1.00 で色付き（外観の「透明度」とも連動）");
            tint_row.set_digits(2);
            tint_row.set_value(settings.double(TOP_BAR_TINT_KEY));

            let syncing = Rc::new(Cell::new(false));
            {
                let settings_wr = settings.clone();
                let sync_wr = syncing.clone();
                tint_row.connect_value_notify(move |r| {
                    if sync_wr.get() {
                        return;
                    }
                    sync_wr.set(true);
                    let _ = settings_wr.set_double(TOP_BAR_TINT_KEY, r.value());
                    sync_wr.set(false);
                });
            }
            {
                let row_weak = tint_row.downgrade();
                let sync_rd = syncing.clone();
                settings.connect_changed(Some(TOP_BAR_TINT_KEY), move |s, k| {
                    if sync_rd.get() {
                        return;
                    }
                    let Some(r) = row_weak.upgrade() else {
                        return;
                    };
                    let val = s.double(k);
                    if (r.value() - val).abs() > 1e-4 {
                        sync_rd.set(true);
                        r.set_value(val);
                        sync_rd.set(false);
                    }
                });
            }
            grp.add(&tint_row);
        }
    }

    let _ = add_feature_switch_row(&grp, config, "hideShellDateMenu");
    let hide_panel_row = add_feature_switch_row(&grp, config, "hidePanel");
    let reclaim_row = add_feature_switch_row(&grp, config, "reclaimSpace");
    if let (Some(hide_r), Some(reclaim_r)) = (hide_panel_row, reclaim_row) {
        reclaim_r.set_sensitive(hide_r.is_active());
        hide_r.connect_active_notify(clone!(
            #[weak]
            reclaim_r,
            move |r| {
                reclaim_r.set_sensitive(r.is_active());
            }
        ));
    }
    let _ = add_feature_switch_row(&grp, config, "autoHideWithPanel");
    let _ = add_feature_switch_row(&grp, config, "topScroll");

    page.add(&grp);
}

fn build_weather_group(
    page: &adw::PreferencesPage,
    config: &Rc<RefCell<NotchConfigStore>>,
    on_rebuild: Rc<dyn Fn()>,
) {
    let grp = adw::PreferencesGroup::builder()
        .title("天気予報")
        .description("ノッチのカレンダータブとデスクトップの天気ウィジェットで共通使用する地域を設定します。")
        .build();

    let cur = config.borrow().weather_location();
    let custom_idx = preset_index_for(&cur);
    let mut labels: Vec<String> = WEATHER_PRESETS
        .iter()
        .map(|p| p.label.to_string())
        .collect();
    if custom_idx.is_none() {
        labels.push(format!("カスタム：{}", cur.name));
    }
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&refs);
    let sel_idx = custom_idx.unwrap_or(WEATHER_PRESETS.len()) as u32;

    let region_row = adw::ComboRow::builder()
        .title("地域")
        .subtitle(markup(&format_location_summary(&cur)))
        .model(&model)
        .selected(sel_idx)
        .build();
    {
        let cfg = config.clone();
        region_row.connect_selected_notify(move |r| {
            let idx = r.selected() as usize;
            if let Some(p) = WEATHER_PRESETS.get(idx) {
                let loc = p.to_location();
                r.set_subtitle(&markup(&format_location_summary(&loc)));
                cfg.borrow_mut().set_weather_location(&loc);
            }
        });
    }
    grp.add(&region_row);

    let search_row = adw::EntryRow::builder()
        .title("都市名で検索（例：浜松・函館・London）")
        .show_apply_button(true)
        .build();
    let result_rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::new(RefCell::new(Vec::new()));
    let search_gen = Rc::new(Cell::new(0u64));
    {
        let grp_weak = grp.downgrade();
        let cfg = config.clone();
        let rr_slot = result_rows.clone();
        let gen_slot = search_gen.clone();
        let rebuild_cb = on_rebuild;
        search_row.connect_apply(move |entry| {
            let Some(grp_strong) = grp_weak.upgrade() else {
                return;
            };
            for old in rr_slot.borrow_mut().drain(..) {
                grp_strong.remove(&old);
            }
            let query = entry.text().to_string();
            let Some(url) = open_meteo_geocoding_url(&query) else {
                return;
            };
            let my_gen = gen_slot.get().wrapping_add(1);
            gen_slot.set(my_gen);

            let status_row = adw::ActionRow::builder()
                .title("検索中…")
                .subtitle(markup(&format!("「{}」の候補を取得しています", query.trim())))
                .build();
            grp_strong.add(&status_row);
            rr_slot.borrow_mut().push(status_row);

            let (tx, rx) = mpsc::channel::<Result<Vec<WeatherSearchResult>, ()>>();
            std::thread::Builder::new()
                .name("ringo-weather-geocode".to_string())
                .spawn(move || {
                    let res = Command::new("curl")
                        .args(["-fsS", "--max-time", "6", &url])
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| parse_geocoding_response(&o.stdout))
                        .ok_or(());
                    let _ = tx.send(res);
                })
                .ok();

            let gw = grp_weak.clone();
            let ew = entry.downgrade();
            let rr_poll = rr_slot.clone();
            let gen_poll = gen_slot.clone();
            let cfg_poll = cfg.clone();
            let rb_poll = rebuild_cb.clone();
            glib::timeout_add_local(Duration::from_millis(120), move || {
                let (Some(grp_live), Some(_entry_live)) = (gw.upgrade(), ew.upgrade()) else {
                    return glib::ControlFlow::Break;
                };
                if gen_poll.get() != my_gen {
                    return glib::ControlFlow::Break;
                }
                match rx.try_recv() {
                    Ok(Ok(results)) => {
                        for old in rr_poll.borrow_mut().drain(..) {
                            grp_live.remove(&old);
                        }
                        if results.is_empty() {
                            let empty_row = adw::ActionRow::builder()
                                .title("該当する都市が見つかりませんでした")
                                .subtitle("別の表記や都市名でお試しください")
                                .build();
                            grp_live.add(&empty_row);
                            rr_poll.borrow_mut().push(empty_row);
                        } else {
                            for item in results.into_iter().take(5) {
                                let coords = format_location_summary(&item.location);
                                let sub = if item.subtitle.is_empty() {
                                    coords
                                } else {
                                    format!("{} — {}", item.subtitle, coords)
                                };
                                let row = adw::ActionRow::builder()
                                    .title(markup(&item.location.name))
                                    .subtitle(markup(&sub))
                                    .activatable(true)
                                    .build();
                                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                                let loc = item.location;
                                let cfg_click = cfg_poll.clone();
                                let rb_click = rb_poll.clone();
                                row.connect_activated(move |_| {
                                    cfg_click.borrow_mut().set_weather_location(&loc);
                                    rb_click();
                                });
                                grp_live.add(&row);
                                rr_poll.borrow_mut().push(row);
                            }
                        }
                        glib::ControlFlow::Break
                    }
                    Ok(Err(())) => {
                        for old in rr_poll.borrow_mut().drain(..) {
                            grp_live.remove(&old);
                        }
                        let err_row = adw::ActionRow::builder()
                            .title("検索できませんでした")
                            .subtitle("オフラインまたは通信エラーです（プリセット地域はオフラインでも選択できます）")
                            .build();
                        grp_live.add(&err_row);
                        rr_poll.borrow_mut().push(err_row);
                        glib::ControlFlow::Break
                    }
                    Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                    Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                }
            });
        });
    }
    grp.add(&search_row);

    let _ = add_feature_switch_row(&grp, config, "weatherAutoRefresh");

    page.add(&grp);
}

fn build_notch_features_group(page: &adw::PreferencesPage, config: &Rc<RefCell<NotchConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title("ノッチ：表示と機能")
        .description("ノッチのピル表示やダッシュボードの各種機能を切り替えます。")
        .build();

    for fid in NOTCH_FEATURE_IDS {
        let _ = add_feature_switch_row(&grp, config, fid);
    }

    page.add(&grp);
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
        .sensitive(blur.enabled)
        .build();

    let col_spin = adw::SpinRow::with_range(BLUR_RADIUS_MIN as f64, BLUR_RADIUS_MAX as f64, 1.0);
    col_spin.set_title("閉じたときのぼかし強度");
    col_spin.set_digits(0);
    col_spin.set_value(blur.collapsed_radius as f64);
    col_spin.set_sensitive(blur.enabled);

    let exp_spin = adw::SpinRow::with_range(BLUR_RADIUS_MIN as f64, BLUR_RADIUS_MAX as f64, 1.0);
    exp_spin.set_title("開いたときのぼかし強度");
    exp_spin.set_digits(0);
    exp_spin.set_value(blur.expanded_radius as f64);
    exp_spin.set_sensitive(blur.enabled);

    {
        let cfg = config.clone();
        enable_row.connect_active_notify(clone!(
            #[weak]
            preset_row,
            #[weak]
            col_spin,
            #[weak]
            exp_spin,
            move |r| {
                let on = r.is_active();
                cfg.borrow_mut().update_blur(|b| b.enabled = on);
                preset_row.set_sensitive(on);
                col_spin.set_sensitive(on);
                exp_spin.set_sensitive(on);
            }
        ));
    }
    grp.add(&enable_row);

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
        .description("タブの表示切り替えやドラッグ（または上下ボタン）で並び順を変更できます（展開時の初期タブは「カレンダー」が優先されます）。")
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

fn build_reset_group(
    page: &adw::PreferencesPage,
    config: &Rc<RefCell<NotchConfigStore>>,
    on_reset: Rc<dyn Fn()>,
) {
    let grp = adw::PreferencesGroup::builder()
        .title("リセット")
        .build();

    let reset_row = adw::ActionRow::builder()
        .title("設定を初期値に戻す")
        .subtitle("メニューバー連携・天気予報・ノッチの設定を初期値に戻します。")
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

/// Build the combined Menu Bar, Weather Forecast & Notch settings page.
pub fn build_menubar_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page_holder: Rc<RefCell<Option<adw::PreferencesPage>>> = Rc::new(RefCell::new(None));
    let config = Rc::new(RefCell::new(NotchConfigStore::new()));
    let reload_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));

    let rebuild_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let rebuild: Rc<dyn Fn()> = {
        let root_weak = root.downgrade();
        let page_holder = page_holder.clone();
        let config = config.clone();
        let rebuild_slot = rebuild_slot.clone();
        Rc::new(move || {
            let Some(root) = root_weak.upgrade() else {
                return;
            };
            if let Some(old) = page_holder.borrow_mut().take() {
                root.remove(&old);
            }

            let page = adw::PreferencesPage::new();
            page.set_vexpand(true);

            let rebuild_cb: Rc<dyn Fn()> = {
                let rs = rebuild_slot.clone();
                Rc::new(move || {
                    if let Some(ref f) = *rs.borrow() {
                        f();
                    }
                })
            };

            build_topbar_group(&page, &config);
            build_weather_group(&page, &config, rebuild_cb.clone());
            build_notch_features_group(&page, &config);
            build_tabs_group(&page, &config);
            build_blur_group(&page, &config);
            build_monitor_group(&page, &config);
            build_reset_group(&page, &config, rebuild_cb);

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
        }
    ));

    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_groups_partition_all_feature_defs_without_overlap() {
        let mut seen = HashSet::new();
        for &id in TOPBAR_FEATURE_IDS
            .iter()
            .chain(WEATHER_FEATURE_IDS.iter())
            .chain(NOTCH_FEATURE_IDS.iter())
        {
            assert!(seen.insert(id), "duplicate feature id in menubar UI: {id}");
            assert!(
                FEATURE_DEFS.iter().any(|f| f.id == id),
                "unknown feature id in menubar UI: {id}"
            );
        }
        for f in FEATURE_DEFS {
            assert!(
                seen.contains(f.id),
                "feature def missing from menubar UI groups: {}",
                f.id
            );
        }
    }
}
