//! Native GTK4 + libadwaita Preferences UI for `notch@ringo.local`.
//! Loaded into `gnome-extensions-app` via `NotchnuxPrefs-1.0.typelib` (`libnotchnux_prefs.so`).

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use notchnux_core::config::{
    preset_index_for, BlurConfig, ConfigStore, BLUR_PRESETS, BLUR_RADIUS_MAX, BLUR_RADIUS_MIN,
    FEATURE_DEFS, TAB_DEFS, WEATHER_PRESETS,
};
use notchnux_core::i18n::{self, tr};

/// libadwaita renders group/row titles, subtitles and descriptions as **Pango
/// markup**, so a bare `&` (e.g. "Wallpaper & Enhancement") makes Pango reject
/// the whole string and the label is left empty:
/// `Gtk-WARNING: Failed to set text '…' from markup due to error parsing markup`.
/// Escape everything passed into those properties.
fn markup(text: &str) -> String {
    glib::markup_escape_text(text).into()
}

fn tr_markup(key: &str) -> String {
    markup(&tr(key))
}

/// Locate and initialize the `notchnux` gettext translation directory.
pub fn init_prefs_i18n(locale_dir: Option<&Path>) {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = locale_dir {
        candidates.push(p.to_path_buf());
    }
    if let Some(env_dir) = std::env::var_os("RINGO_NOTCH_LOCALE_DIR") {
        if !env_dir.is_empty() {
            candidates.push(PathBuf::from(env_dir));
        }
    }
    candidates.push(PathBuf::from("/run/current-system/sw/share/locale"));
    candidates.push(PathBuf::from(
        "/run/current-system/sw/share/gnome-shell/extensions/notch@ringo.local/locale",
    ));

    let chosen = candidates
        .iter()
        .find(|dir| dir.join("ja/LC_MESSAGES/notchnux.mo").is_file())
        .or_else(|| candidates.first());
    if let Some(dir) = chosen {
        i18n::init_i18n(dir);
    }
}

/// Launch the Notch preferences window as a standalone single-instance libadwaita app.
pub fn run_standalone_app() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id("org.ringo.NotchPrefs")
        .build();
    app.connect_activate(|app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        init_prefs_i18n(None);
        let win = adw::PreferencesWindow::builder()
            .application(app)
            .title(tr("Notch Settings"))
            .default_width(660)
            .default_height(760)
            .build();
        fill_preferences_window(&win);
        win.present();
    });
    app.run_with_args(&Vec::<String>::new())
}

#[allow(deprecated)]
#[no_mangle]
pub extern "C" fn notchnux_prefs_fill_window(
    window_ptr: *mut glib::gobject_ffi::GObject,
    ext_path: *const c_char,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if window_ptr.is_null() {
            return;
        }
        if !gtk::is_initialized() {
            let _ = adw::init();
        }
        if !ext_path.is_null() {
            let p = unsafe { CStr::from_ptr(ext_path).to_string_lossy().into_owned() };
            if !p.is_empty() {
                let loc = PathBuf::from(p).join("locale");
                init_prefs_i18n(Some(&loc));
            } else {
                init_prefs_i18n(None);
            }
        } else {
            init_prefs_i18n(None);
        }

        let obj: glib::Object = unsafe { glib::translate::from_glib_none(window_ptr) };
        let Ok(window) = obj.downcast::<adw::PreferencesWindow>() else {
            eprintln!("NotchNuxPrefs: window argument is not an AdwPreferencesWindow");
            return;
        };

        fill_preferences_window(&window);
    }));
}

#[allow(deprecated)]
pub fn fill_preferences_window(window: &adw::PreferencesWindow) {
    let config = Rc::new(RefCell::new(ConfigStore::new()));

    // ---- General (Blur, Monitor, Tabs, Features, About) ----
    let page1 = adw::PreferencesPage::builder()
        .title(tr_markup("General"))
        .icon_name("preferences-system-symbolic")
        .build();

    build_weather_group(&page1, &config);
    build_blur_group(&page1, &config);
    build_monitor_group(&page1, &config);
    build_tabs_group(&page1, &config);
    build_features_group(&page1, &config);
    build_about_group(&page1, window, &config);

    window.add(&page1);
}

fn build_weather_group(page: &adw::PreferencesPage, config: &Rc<RefCell<ConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Weather Forecast"))
        .description(tr_markup(
            "Set the region shared by the Notch calendar weather panel and desktop weather widget.",
        ))
        .build();

    let cur = config.borrow().weather_location();
    let custom_idx = preset_index_for(&cur);
    let mut labels: Vec<String> = WEATHER_PRESETS.iter().map(|p| p.label.to_string()).collect();
    if custom_idx.is_none() {
        labels.push(format!("{}: {}", tr("Custom"), cur.name));
    }
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&refs);
    let sel_idx = custom_idx.unwrap_or(WEATHER_PRESETS.len()) as u32;

    let row = adw::ComboRow::builder()
        .title(tr_markup("Region"))
        .model(&model)
        .selected(sel_idx)
        .build();
    let cfg = config.clone();
    row.connect_selected_notify(move |r| {
        let idx = r.selected() as usize;
        if let Some(p) = WEATHER_PRESETS.get(idx) {
            cfg.borrow_mut().set_weather_location(&p.to_location());
        }
    });
    grp.add(&row);
    page.add(&grp);
}

fn build_blur_group(page: &adw::PreferencesPage, config: &Rc<RefCell<ConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Glass & Blur"))
        .description(tr_markup("Configure backdrop blur style and radius for collapsed pill and dashboard."))
        .build();

    let blur: BlurConfig = config.borrow().blur();

    let enable_row = adw::SwitchRow::builder()
        .title(tr_markup("Enable backdrop blur"))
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

    let preset_labels: Vec<String> = BLUR_PRESETS.iter().map(|p| tr(p.label)).collect();
    let preset_refs: Vec<&str> = preset_labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&preset_refs);
    let sel_idx = BLUR_PRESETS
        .iter()
        .position(|p| p.id == blur.preset)
        .unwrap_or(0) as u32;

    let preset_row = adw::ComboRow::builder()
        .title(tr_markup("Glass Preset"))
        .model(&model)
        .selected(sel_idx)
        .build();

    let col_spin = adw::SpinRow::with_range(BLUR_RADIUS_MIN as f64, BLUR_RADIUS_MAX as f64, 1.0);
    col_spin.set_title(&tr("Pill Blur Radius"));
    col_spin.set_value(blur.collapsed_radius as f64);

    let exp_spin = adw::SpinRow::with_range(BLUR_RADIUS_MIN as f64, BLUR_RADIUS_MAX as f64, 1.0);
    exp_spin.set_title(&tr("Dashboard Blur Radius"));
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
        let syncing = syncing;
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

fn build_monitor_group(page: &adw::PreferencesPage, config: &Rc<RefCell<ConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Display"))
        .description(tr_markup("Choose which monitor shows the notch island."))
        .build();

    let mut keys = vec!["primary".to_string(), "all".to_string()];
    let mut labels = vec![tr("Primary Monitor"), tr("All Monitors")];

    if let Some(display) = gdk::Display::default() {
        let monitors = display.monitors();
        for i in 0..monitors.n_items() {
            let desc = monitors
                .item(i)
                .and_then(|o| o.downcast::<gdk::Monitor>().ok())
                .and_then(|m| m.connector().map(|c| c.to_string()))
                .unwrap_or_else(|| format!("Monitor {}", i + 1));
            keys.push(i.to_string());
            labels.push(format!("{} ({desc})", i + 1));
        }
    }

    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&refs);
    let current = config.borrow().display_monitor();
    let sel_idx = keys.iter().position(|k| k == &current).unwrap_or(0) as u32;

    let row = adw::ComboRow::builder()
        .title(tr_markup("Target Monitor"))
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

fn build_tabs_group(page: &adw::PreferencesPage, config: &Rc<RefCell<ConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Dashboard Tabs"))
        .description(tr_markup(
            "Toggle visibility and drag rows (or use arrows) to reorder tabs.",
        ))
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
            .title(tr_markup(def.label))
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("list-drag-handle-symbolic"));
        row.add_prefix(&gtk::Image::from_icon_name(def.icon));

        let drag = gtk::DragSource::builder()
            .actions(gdk::DragAction::MOVE)
            .build();
        drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&id.to_value())));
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
        let config = config.clone();
        switch.connect_state_set(move |_, state| {
            config.borrow_mut().set_tab_enabled(id, state);
            glib::Propagation::Proceed
        });
        row.add_suffix(&switch);
        grp.add(&row);
        rows.push((id, row, up, down));
    }
    page.add(&grp);

    // Sort the preference group's existing rows in place. Unparenting a row
    // during a drop cancels its GTK drag, and would also discard keyboard focus.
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
            for (id, up, down) in &buttons {
                if let (Some(up), Some(down)) = (up.upgrade(), down.upgrade()) {
                    up.set_sensitive(order.first().is_some_and(|first| first != id));
                    down.set_sensitive(order.last().is_some_and(|last| last != id));
                }
            }
            *sort_order.borrow_mut() = order;
            // Only this row changed its position relative to the other rows.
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

        let target = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        let target_row = row.downgrade();
        let move_tab = move_tab.clone();
        target.connect_drop(move |_, value, _, _| {
            match (target_row.upgrade(), value.get::<String>()) {
                (Some(row), Ok(source)) => move_tab(&source, row.index()),
                _ => false,
            }
        });
        row.add_controller(target);
    }
}

fn build_features_group(page: &adw::PreferencesPage, config: &Rc<RefCell<ConfigStore>>) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Features & Panel Integration"))
        .description(tr_markup("Enable or disable individual pill indicators and top-bar hiding."))
        .build();

    for f in FEATURE_DEFS {
        let row = adw::SwitchRow::builder()
            .title(tr_markup(f.label))
            .subtitle(tr_markup(f.description))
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

#[allow(deprecated)]
fn build_about_group(
    page: &adw::PreferencesPage,
    window: &adw::PreferencesWindow,
    config: &Rc<RefCell<ConfigStore>>,
) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Reset"))
        .build();

    let reset_row = adw::ActionRow::builder()
        .title(tr_markup("Reset Settings to Defaults"))
        .build();
    let reset_btn = gtk::Button::builder()
        .label(tr("Reset"))
        .valign(gtk::Align::Center)
        .build();
    reset_btn.add_css_class("destructive-action");
    {
        let cfg = config.clone();
        let win = window.clone();
        reset_btn.connect_clicked(move |_| {
            cfg.borrow_mut().reset_to_defaults();
            win.close();
        });
    }
    reset_row.add_suffix(&reset_btn);
    grp.add(&reset_row);

    page.add(&grp);
}

#[cfg(test)]
mod tests {
    use super::*;
    use notchnux_core::config::WeatherLocation;

    #[test]
    fn presets_and_defs_are_complete() {
        assert_eq!(TAB_DEFS.len(), 3);
        assert_eq!(
            TAB_DEFS.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec!["calendar", "system", "notifications"]
        );
        assert_eq!(FEATURE_DEFS.len(), 13);
        assert!(!BLUR_PRESETS.is_empty());
        assert_eq!(WEATHER_PRESETS.len(), 55);
        assert_eq!(WeatherLocation::default().name, "東京");
    }
}
