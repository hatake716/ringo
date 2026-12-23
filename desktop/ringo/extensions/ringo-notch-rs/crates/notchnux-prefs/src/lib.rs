//! Native GTK4 + libadwaita Preferences UI for `notch@ringo.local`.
//! Loaded into `gnome-extensions-app` via `NotchnuxPrefs-1.0.typelib` (`libnotchnux_prefs.so`).

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use notchnux_core::config::{
    BlurConfig, ConfigStore, BLUR_PRESETS, BLUR_RADIUS_MAX, BLUR_RADIUS_MIN,
    ENHANCE_CONTRAST_RANGE, ENHANCE_SATURATION_RANGE, ENHANCE_SHARPEN_RANGE, FEATURE_DEFS,
    TAB_DEFS,
};
use notchnux_core::i18n::{self, tr};
use notchnux_core::shelf::ShelfHelper;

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

    // ---- Page 1: General (Blur, Monitor, Tabs, Features, Tray Mirror) ----
    let page1 = adw::PreferencesPage::builder()
        .title(tr_markup("General"))
        .icon_name("preferences-system-symbolic")
        .build();

    build_blur_group(&page1, &config);
    build_monitor_group(&page1, &config);
    build_tabs_group(&page1, &config);
    build_features_group(&page1, &config);
    build_tray_mirror_group(&page1, &config);

    // ---- Page 2: Wallpaper, Shelf & About ----
    let page2 = adw::PreferencesPage::builder()
        .title(tr_markup("Wallpaper & Shelf"))
        .icon_name("preferences-desktop-wallpaper-symbolic")
        .build();

    build_wallpaper_group(&page2, window, &config);
    build_shelf_group(&page2);
    build_about_group(&page2, window, &config);

    window.add(&page1);
    window.add(&page2);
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
        .description(tr_markup("Enable or disable individual pill indicators, tray mirroring, and top-bar hiding."))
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

fn build_tray_mirror_group(page: &adw::PreferencesPage, config: &Rc<RefCell<ConfigStore>>) {
    let items = config.borrow().tray_mirror_items();
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Mirrored Tray Items"))
        .description(tr_markup("Select which top-bar status items appear inside the System tab mirror."))
        .build();

    if items.is_empty() {
        let info = adw::ActionRow::builder()
            .title(tr_markup("No external indicators published yet"))
            .subtitle(tr_markup("Enable Mirror top-bar indicators and open the System tab once to discover indicators."))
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

#[allow(deprecated)]
fn build_wallpaper_group(
    page: &adw::PreferencesPage,
    window: &adw::PreferencesWindow,
    config: &Rc<RefCell<ConfigStore>>,
) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Wallpaper & Enhancement"))
        .description(tr_markup("Configure automatic wallpaper rotation and image tuning."))
        .build();

    let wp = config.borrow().wallpaper();

    let folder_row = adw::ActionRow::builder()
        .title(tr_markup("Wallpaper Folder"))
        .subtitle(markup(&if wp.folder.is_empty() {
            tr("Not set")
        } else {
            wp.folder.clone()
        }))
        .build();
    let choose_btn = gtk::Button::builder()
        .label(tr("Choose…"))
        .valign(gtk::Align::Center)
        .build();
    {
        let cfg = config.clone();
        let fr = folder_row.clone();
        let win = window.clone();
        choose_btn.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::builder()
                .title(tr_markup("Select Wallpaper Folder"))
                .modal(true)
                .build();
            let cfg2 = cfg.clone();
            let fr2 = fr.clone();
            dialog.select_folder(Some(&win), gio::Cancellable::NONE, move |res| {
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
        .title(tr_markup("Auto-rotate wallpapers"))
        .active(wp.rotation_enabled)
        .build();
    {
        let cfg = config.clone();
        rot_sw.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut().update_wallpaper(|w| w.rotation_enabled = on);
        });
    }
    grp.add(&rot_sw);

    let int_spin = adw::SpinRow::with_range(5.0, 86400.0, 15.0);
    int_spin.set_title(&tr("Rotation Interval (seconds)"));
    int_spin.set_value(wp.interval_sec as f64);
    {
        let cfg = config.clone();
        int_spin.connect_value_notify(move |r| {
            let v = r.value().round() as i32;
            cfg.borrow_mut().update_wallpaper(|w| w.interval_sec = v);
        });
    }
    grp.add(&int_spin);

    let order_model = gtk::StringList::new(&[&tr("Sequential"), &tr("Random")]);
    let order_row = adw::ComboRow::builder()
        .title(tr_markup("Rotation Order"))
        .model(&order_model)
        .selected(if wp.order == "random" { 1 } else { 0 })
        .build();
    {
        let cfg = config.clone();
        order_row.connect_selected_notify(move |r| {
            let ord = if r.selected() == 1 { "random" } else { "sequential" };
            cfg.borrow_mut().update_wallpaper(|w| w.order = ord.to_string());
        });
    }
    grp.add(&order_row);

    let auto_land = adw::SwitchRow::builder()
        .title(tr_markup("Rotate portrait wallpapers to landscape"))
        .active(wp.auto_landscape)
        .build();
    {
        let cfg = config.clone();
        auto_land.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut().update_wallpaper(|w| w.auto_landscape = on);
        });
    }
    grp.add(&auto_land);

    let pause_bat = adw::SwitchRow::builder()
        .title(tr_markup("Pause rotation on battery"))
        .active(wp.pause_on_battery)
        .build();
    {
        let cfg = config.clone();
        pause_bat.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut().update_wallpaper(|w| w.pause_on_battery = on);
        });
    }
    grp.add(&pause_bat);

    let pause_fs = adw::SwitchRow::builder()
        .title(tr_markup("Pause rotation in fullscreen"))
        .active(wp.pause_on_fullscreen)
        .build();
    {
        let cfg = config.clone();
        pause_fs.connect_active_notify(move |r| {
            let on = r.is_active();
            cfg.borrow_mut().update_wallpaper(|w| w.pause_on_fullscreen = on);
        });
    }
    grp.add(&pause_fs);

    let enh_sw = adw::SwitchRow::builder()
        .title(tr_markup("Enhance image sharpness & color"))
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

    let enh_mode_model = gtk::StringList::new(&[&tr("Auto"), &tr("Manual")]);
    let enh_mode = adw::ComboRow::builder()
        .title(tr_markup("Enhancement Mode"))
        .model(&enh_mode_model)
        .selected(if wp.enhance_mode == "manual" { 1 } else { 0 })
        .build();
    {
        let cfg = config.clone();
        enh_mode.connect_selected_notify(move |r| {
            let mode = if r.selected() == 1 { "manual" } else { "auto" };
            cfg.borrow_mut().update_wallpaper(|w| w.enhance_mode = mode.to_string());
        });
    }
    grp.add(&enh_mode);

    add_debounced_slider_row(
        &grp,
        &tr("Sharpness"),
        ENHANCE_SHARPEN_RANGE,
        0.05,
        wp.enhance_sharpen,
        config,
        |w, v| w.enhance_sharpen = v,
    );
    add_debounced_slider_row(
        &grp,
        &tr("Contrast"),
        ENHANCE_CONTRAST_RANGE,
        0.02,
        wp.enhance_contrast,
        config,
        |w, v| w.enhance_contrast = v,
    );
    add_debounced_slider_row(
        &grp,
        &tr("Saturation"),
        ENHANCE_SATURATION_RANGE,
        0.02,
        wp.enhance_saturation,
        config,
        |w, v| w.enhance_saturation = v,
    );

    page.add(&grp);
}

fn add_debounced_slider_row<F: Fn(&mut notchnux_core::config::WallpaperConfig, f64) + 'static>(
    grp: &adw::PreferencesGroup,
    title: &str,
    range: (f64, f64),
    step: f64,
    initial: f64,
    config: &Rc<RefCell<ConfigStore>>,
    setter: F,
) {
    let row = adw::ActionRow::builder().title(markup(title)).build();
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, range.0, range.1, step);
    scale.set_value(initial);
    scale.set_size_request(180, -1);
    scale.set_draw_value(true);
    scale.set_digits(2);
    scale.set_valign(gtk::Align::Center);

    let debounce_slot: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let setter_rc = Rc::new(setter);
    let cfg = config.clone();
    scale.connect_value_changed(move |s| {
        if let Some(id) = debounce_slot.borrow_mut().take() {
            notchnux_core::remove_source_if_present(id);
        }
        let val = s.value();
        let cfg2 = cfg.clone();
        let set2 = setter_rc.clone();
        let slot2 = debounce_slot.clone();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(350), move || {
            *slot2.borrow_mut() = None;
            cfg2.borrow_mut().update_wallpaper(|w| set2(w, val));
        });
        *debounce_slot.borrow_mut() = Some(id);
    });
    row.add_suffix(&scale);
    grp.add(&row);
}

fn build_shelf_group(page: &adw::PreferencesPage) {
    let shelf = ShelfHelper::new();
    let dir_str = shelf.shelf_dir().to_string_lossy().into_owned();
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("Shelf"))
        .description(markup(&dir_str))
        .build();

    let open_row = adw::ActionRow::builder()
        .title(tr_markup("Open Shelf Directory"))
        .build();
    let open_btn = gtk::Button::builder()
        .label(tr("Open"))
        .valign(gtk::Align::Center)
        .build();
    {
        let s = shelf.clone();
        open_btn.connect_clicked(move |_| {
            s.open_file(s.shelf_dir());
        });
    }
    open_row.add_suffix(&open_btn);
    grp.add(&open_row);

    let clear_row = adw::ActionRow::builder()
        .title(tr_markup("Clear All Staged Files"))
        .build();
    let clear_btn = gtk::Button::builder()
        .label(tr("Clear"))
        .valign(gtk::Align::Center)
        .build();
    clear_btn.add_css_class("destructive-action");
    clear_btn.connect_clicked(move |_| shelf.clear_shelf());
    clear_row.add_suffix(&clear_btn);
    grp.add(&clear_row);

    page.add(&grp);
}

#[allow(deprecated)]
fn build_about_group(
    page: &adw::PreferencesPage,
    window: &adw::PreferencesWindow,
    config: &Rc<RefCell<ConfigStore>>,
) {
    let grp = adw::PreferencesGroup::builder()
        .title(tr_markup("About NotchNux"))
        .build();

    let ver = adw::ActionRow::builder()
        .title(tr_markup("Version"))
        .subtitle("1.3.0 (Rust)")
        .build();
    grp.add(&ver);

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

    #[test]
    fn presets_and_defs_are_complete() {
        assert_eq!(TAB_DEFS.len(), 8);
        assert_eq!(FEATURE_DEFS.len(), 17);
        assert!(!BLUR_PRESETS.is_empty());
    }
}
