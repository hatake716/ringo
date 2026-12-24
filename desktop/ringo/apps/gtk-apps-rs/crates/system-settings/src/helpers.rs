//! Shared helpers for system-settings panels (GSettings lookup, D-Bus errors,
//! error alerts, NFKC+casefold search normalization).

use adw::prelude::*;
use glib::translate::from_glib_full;

/// Normalize text with Unicode NFKC followed by full Unicode casefold, matching
/// Python's `unicodedata.normalize("NFKC", text).casefold()`.
pub fn normalize_search(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    unsafe {
        let normalized = glib::ffi::g_utf8_normalize(
            text.as_ptr() as *const libc::c_char,
            text.len() as isize,
            glib::ffi::G_NORMALIZE_ALL_COMPOSE,
        );
        if normalized.is_null() {
            return text.to_lowercase();
        }
        let folded = glib::ffi::g_utf8_casefold(normalized, -1);
        glib::ffi::g_free(normalized as glib::ffi::gpointer);
        if folded.is_null() {
            return text.to_lowercase();
        }
        let out: glib::GString = from_glib_full(folded);
        out.to_string()
    }
}

/// Look up a `Gio.SettingsSchema` across both default schema directories and
/// `RINGO_DESKTOP_SCHEMA_DIR`.
pub fn lookup_schema(schema_id: &str) -> Option<gio::SettingsSchema> {
    let default = gio::SettingsSchemaSource::default();
    if let Some(found) = default.as_ref().and_then(|s| s.lookup(schema_id, true)) {
        return Some(found);
    }
    let dir = std::env::var(common_glass::SCHEMA_DIR_ENV).unwrap_or_default();
    if !dir.is_empty() {
        if let Ok(custom) = gio::SettingsSchemaSource::from_directory(&dir, default.as_ref(), false)
        {
            if let Some(found) = custom.lookup(schema_id, false) {
                return Some(found);
            }
        }
    }
    None
}

/// Safely construct `Gio.Settings` only when the schema is installed.
pub fn try_settings(schema_id: &str) -> Option<gio::Settings> {
    let schema = lookup_schema(schema_id)?;
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

/// Safely construct relocatable `Gio.Settings` at `path` only when installed.
pub fn try_settings_with_path(schema_id: &str, path: &str) -> Option<gio::Settings> {
    let schema = lookup_schema(schema_id)?;
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        Some(path),
    ))
}

/// Extract `(remote_error_name, stripped_message)` from a `GLib::Error`, matching
/// Python's `_remote_error`. Returns `"timeout"` when timed out locally.
pub fn dbus_error_parts(err: &glib::Error) -> (String, String) {
    let name = gio::DBusError::remote_error(err)
        .map(|s| s.to_string())
        .unwrap_or_default();
    let msg = err.message().to_string();
    let prefix = format!("GDBus.Error:{name}: ");
    if !name.is_empty() && msg.starts_with(&prefix) {
        (name, msg[prefix.len()..].to_string())
    } else if name.is_empty() && err.matches(gio::IOErrorEnum::TimedOut) {
        ("timeout".to_string(), msg)
    } else {
        (name, msg)
    }
}

/// Short error message matching Python's `error.message.split(":")[-1].strip()`.
pub fn dbus_short_error(err: &glib::Error) -> String {
    let msg = err.message();
    msg.rsplit(':')
        .next()
        .unwrap_or(msg)
        .trim()
        .to_string()
}

/// Present an `Adw.AlertDialog` on the owning `Adw.ApplicationWindow`, if realized.
pub fn show_error_for<W: IsA<gtk::Widget>>(widget: &W, heading: &str, body: &str) {
    let Some(window) = widget.root().and_downcast::<adw::ApplicationWindow>() else {
        return;
    };
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_response("ok", "閉じる");
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("ok");
    dialog.present(Some(&window));
}

/// Build a dimmed right-aligned suffix label.
pub fn dim_value_label(
    text: &str,
    selectable: bool,
    ellipsize: bool,
    max_width_chars: Option<i32>,
) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("dimmed");
    label.set_selectable(selectable);
    if ellipsize {
        label.set_ellipsize(pango::EllipsizeMode::End);
    }
    if let Some(chars) = max_width_chars {
        label.set_max_width_chars(chars);
    }
    label
}

/// Prevent a `gtk::Scale` inside a `ScrolledWindow` from hijacking scroll-wheel
/// gestures intended to scroll the surrounding settings page.
pub fn disable_scale_scroll(scale: &gtk::Scale) {
    let model = scale.observe_controllers();
    let mut to_remove = Vec::new();
    for i in 0..model.n_items() {
        if let Some(obj) = model.item(i) {
            if let Ok(ctrl) = obj.downcast::<gtk::EventControllerScroll>() {
                to_remove.push(ctrl);
            }
        }
    }
    for ctrl in to_remove {
        scale.remove_controller(&ctrl);
    }
}

/// Build a single-row status/fallback `PreferencesGroup`.
pub fn status_group(title: &str, subtitle: Option<&str>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let row = adw::ActionRow::builder().title(title).build();
    if let Some(sub) = subtitle {
        row.set_subtitle(sub);
    }
    group.add(&row);
    group
}
