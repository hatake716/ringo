use std::cell::{Cell, RefCell};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use adw::prelude::*;
use finder_model::{
    format_item_count, format_size, format_timestamp, stat_entry, tr, user_dirs, FileEntry,
    FinderPrefs, SortKey, SortOrder, TagManager, ViewMode,
};
use finder_ops::{
    apps_for_mime, compute_total_size, create_new_folder, launch_app_on_paths,
    unique_archive_dest, ConflictResolution,
};
use gio::prelude::AppInfoExt;

fn validate_entry_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(tr("Name cannot be empty").into_owned());
    }
    if trimmed == "." || trimmed == ".." {
        return Err(tr("Invalid name").into_owned());
    }
    if trimmed.contains('/') || trimmed.contains('\0') {
        return Err(tr("Name cannot contain '/'").into_owned());
    }
    Ok(trimmed.to_string())
}

fn rename_stem_char_len(name: &str, is_dir: bool) -> i32 {
    if is_dir {
        return name.chars().count() as i32;
    }
    if name.starts_with('.') && !name[1..].contains('.') {
        return name.chars().count() as i32;
    }
    match Path::new(name).file_stem().and_then(|s| s.to_str()) {
        Some(stem) if !stem.is_empty() => stem.chars().count() as i32,
        _ => name.chars().count() as i32,
    }
}

fn strip_archive_suffix(name: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        ".tar.gz",
        ".tar.xz",
        ".tar.zst",
        ".tar.bz2",
        ".tgz",
        ".txz",
        ".tzst",
        ".tbz2",
        ".zip",
        ".7z",
    ];
    let lower = name.to_ascii_lowercase();
    for suffix in SUFFIXES {
        if lower.ends_with(suffix) && name.len() >= suffix.len() {
            return &name[..name.len() - suffix.len()];
        }
    }
    name
}

fn has_compress_extension(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".zip", ".tar.gz", ".tar.xz", ".tar.zst", ".7z"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn archive_name_with_ext(current: &str, new_ext: &str) -> String {
    let trimmed = current.trim();
    let base = strip_archive_suffix(trimmed);
    let stem = if base.is_empty() { "Archive" } else { base };
    format!("{stem}{new_ext}")
}

fn expand_tilde_and_resolve(raw: &str, current_dir: &Path) -> PathBuf {
    let trimmed = raw.trim();
    let home = user_dirs().home;
    if trimmed.is_empty() {
        return current_dir.to_path_buf();
    }
    if trimmed == "~" {
        return home;
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.join(rest);
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        current_dir.join(p)
    }
}

fn complete_directory_prefix(raw: &str, current_dir: &Path) -> (Option<String>, Vec<String>) {
    let trimmed = raw.trim_start();
    let ends_with_slash = trimmed.ends_with('/') || trimmed.is_empty();
    let expanded = expand_tilde_and_resolve(trimmed, current_dir);

    let (search_dir, name_prefix) = if ends_with_slash {
        (expanded, String::new())
    } else {
        let parent = expanded
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        let prefix = expanded
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        (parent, prefix)
    };

    let Ok(rd) = std::fs::read_dir(&search_dir) else {
        return (None, Vec::new());
    };

    let mut matches: Vec<String> = rd
        .filter_map(|res| res.ok())
        .filter_map(|ent| {
            let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false)
                || ent.path().is_dir();
            if !is_dir {
                return None;
            }
            let fname = ent.file_name().to_string_lossy().to_string();
            if !name_prefix.starts_with('.') && fname.starts_with('.') && name_prefix.is_empty() {
                return None;
            }
            if fname.starts_with(&name_prefix) {
                Some(fname)
            } else {
                None
            }
        })
        .collect();
    matches.sort();

    if matches.is_empty() {
        return (None, Vec::new());
    }

    let common = if matches.len() == 1 {
        format!("{}/", matches[0])
    } else {
        let first = &matches[0];
        let mut lcp_len = first.len();
        for m in &matches[1..] {
            let mut common_bytes = 0;
            for (a, b) in first.chars().zip(m.chars()) {
                if a != b {
                    break;
                }
                common_bytes += a.len_utf8();
            }
            lcp_len = lcp_len.min(common_bytes);
        }
        first[..lcp_len].to_string()
    };

    let base_prefix = if ends_with_slash {
        trimmed.to_string()
    } else if let Some(idx) = trimmed.rfind('/') {
        trimmed[..=idx].to_string()
    } else {
        String::new()
    };

    (Some(format!("{base_prefix}{common}")), matches)
}

fn validate_server_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err(tr("Enter a server address").into_owned());
    }
    let supported = [
        "smb://", "sftp://", "davs://", "dav://", "ftp://", "ftps://", "nfs://", "afp://",
    ];
    let Some(scheme) = supported.iter().find(|s| url.starts_with(*s)) else {
        return Err(
            tr("Supported schemes: smb://, sftp://, davs://, ftp://, nfs://").into_owned(),
        );
    };
    let rest = &url[scheme.len()..];
    if rest.trim_matches('/').is_empty() {
        return Err(tr("Server hostname cannot be empty").into_owned());
    }
    Ok(url.to_string())
}

fn tag_dot_css_class(name: &str) -> &'static str {
    match name {
        "Red" => "tag-dot-red",
        "Orange" => "tag-dot-orange",
        "Yellow" => "tag-dot-yellow",
        "Green" => "tag-dot-green",
        "Blue" => "tag-dot-blue",
        "Purple" => "tag-dot-purple",
        _ => "tag-dot-gray",
    }
}

fn format_mode_rwx(mode: u32) -> String {
    let bit = |mask: u32, ch: char| if (mode & mask) != 0 { ch } else { '-' };
    format!(
        "{}{}{}{}{}{}{}{}{}",
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        bit(0o100, 'x'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        bit(0o010, 'x'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        bit(0o001, 'x'),
    )
}

fn system_time_to_secs(res: std::io::Result<std::time::SystemTime>) -> i64 {
    res.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn attach_escape_close(win: &adw::Window) {
    let key_ctrl = gtk::EventControllerKey::new();
    let win_weak = win.downgrade();
    key_ctrl.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(w) = win_weak.upgrade() {
                w.close();
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    win.add_controller(key_ctrl);
}

fn build_dialog_window(
    parent: Option<&gtk::Window>,
    title: &str,
    width: i32,
    modal: bool,
) -> (adw::Window, adw::HeaderBar, gtk::Box) {
    let builder = adw::Window::builder()
        .title(title)
        .default_width(width)
        .resizable(false)
        .modal(modal);
    let win = if let Some(p) = parent {
        builder.transient_for(p).build()
    } else {
        builder.build()
    };

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(16);
    body.set_margin_bottom(16);
    body.set_margin_start(18);
    body.set_margin_end(18);
    toolbar.set_content(Some(&body));
    win.set_content(Some(&toolbar));
    attach_escape_close(&win);

    (win, header, body)
}

pub fn show_error_dialog(parent: Option<&gtk::Window>, title: &str, detail: &str) {
    let dlg = adw::AlertDialog::new(Some(title), Some(detail));
    dlg.add_response("ok", &tr("OK"));
    dlg.set_default_response(Some("ok"));
    dlg.set_close_response("ok");
    dlg.present(parent.map(|w| w.upcast_ref::<gtk::Widget>()));
}

pub fn show_confirm_dialog(
    parent: Option<&gtk::Window>,
    title: &str,
    body: &str,
    confirm_label: &str,
    destructive: bool,
    on_confirm: Box<dyn FnOnce()>,
) {
    let dlg = adw::AlertDialog::new(Some(title), Some(body));
    dlg.add_response("cancel", &tr("Cancel"));
    dlg.add_response("confirm", confirm_label);
    if destructive {
        dlg.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
        dlg.set_default_response(Some("cancel"));
    } else {
        dlg.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("confirm"));
    }
    dlg.set_close_response("cancel");

    let cb_slot = Rc::new(RefCell::new(Some(on_confirm)));
    dlg.connect_response(None, move |_d, resp| {
        if resp == "confirm" {
            if let Some(cb) = cb_slot.borrow_mut().take() {
                cb();
            }
        }
    });
    dlg.present(parent.map(|w| w.upcast_ref::<gtk::Widget>()));
}

pub fn show_new_folder_dialog(
    parent: &gtk::Window,
    dir: PathBuf,
    on_created: Box<dyn FnOnce(PathBuf)>,
) {
    let title = tr("New Folder");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 390, true);

    let prompt_lbl = gtk::Label::new(Some(&tr("Folder name:")));
    prompt_lbl.set_xalign(0.0);
    body.append(&prompt_lbl);

    let default_name = tr("Untitled Folder");
    let entry = gtk::Entry::new();
    entry.set_text(&default_name);
    entry.set_activates_default(true);
    body.append(&entry);

    let error_lbl = gtk::Label::new(None);
    error_lbl.set_xalign(0.0);
    error_lbl.set_wrap(true);
    error_lbl.add_css_class("error");
    error_lbl.add_css_class("caption");
    error_lbl.set_visible(false);
    body.append(&error_lbl);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);

    let cancel_btn = gtk::Button::with_label(&tr("Cancel"));
    let create_btn = gtk::Button::with_label(&tr("Create"));
    create_btn.add_css_class("suggested-action");
    btn_row.append(&cancel_btn);
    btn_row.append(&create_btn);
    body.append(&btn_row);

    let win_weak = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_weak.upgrade() {
            w.close();
        }
    });

    let cb_slot = Rc::new(RefCell::new(Some(on_created)));
    let submit = {
        let entry = entry.clone();
        let error_lbl = error_lbl.clone();
        let win_weak = win.downgrade();
        let cb_slot = Rc::clone(&cb_slot);
        move || {
            let valid_name = match validate_entry_name(&entry.text()) {
                Ok(n) => n,
                Err(msg) => {
                    error_lbl.set_text(&msg);
                    error_lbl.set_visible(true);
                    return;
                }
            };
            match create_new_folder(&dir, &valid_name) {
                Ok((created, _undo)) => {
                    if let Some(cb) = cb_slot.borrow_mut().take() {
                        cb(created);
                    }
                    if let Some(w) = win_weak.upgrade() {
                        w.close();
                    }
                }
                Err(err) => {
                    error_lbl.set_text(&err.to_string());
                    error_lbl.set_visible(true);
                }
            }
        }
    };

    let submit_btn = submit.clone();
    create_btn.connect_clicked(move |_| submit_btn());
    entry.connect_activate(move |_| submit());

    let create_btn_ref = create_btn.clone();
    let error_ref = error_lbl.clone();
    entry.connect_changed(move |e| {
        let valid = validate_entry_name(&e.text());
        create_btn_ref.set_sensitive(valid.is_ok());
        if let Err(msg) = valid {
            error_ref.set_text(&msg);
            error_ref.set_visible(true);
        } else {
            error_ref.set_visible(false);
        }
    });

    win.present();
    let entry_focus = entry.clone();
    glib::idle_add_local_once(move || {
        entry_focus.grab_focus();
        entry_focus.select_region(0, -1);
    });
}

pub fn show_rename_dialog(
    parent: &gtk::Window,
    entry_item: &FileEntry,
    on_rename: Box<dyn FnOnce(String)>,
) {
    let title = tr("Rename");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 400, true);

    let original_name = entry_item.name.clone();
    let parent_dir = entry_item
        .path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"));
    let stem_chars = rename_stem_char_len(&entry_item.name, entry_item.is_dir);

    let lbl = gtk::Label::new(Some(&format!("{}:", tr("New name"))));
    lbl.set_xalign(0.0);
    body.append(&lbl);

    let entry = gtk::Entry::new();
    entry.set_text(&original_name);
    body.append(&entry);

    let error_lbl = gtk::Label::new(None);
    error_lbl.set_xalign(0.0);
    error_lbl.set_wrap(true);
    error_lbl.add_css_class("error");
    error_lbl.add_css_class("caption");
    error_lbl.set_visible(false);
    body.append(&error_lbl);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);
    let cancel_btn = gtk::Button::with_label(&tr("Cancel"));
    let rename_btn = gtk::Button::with_label(&tr("Rename"));
    rename_btn.add_css_class("suggested-action");
    rename_btn.set_sensitive(false);
    btn_row.append(&cancel_btn);
    btn_row.append(&rename_btn);
    body.append(&btn_row);

    let win_weak = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_weak.upgrade() {
            w.close();
        }
    });

    let validate_rename = {
        let original_name = original_name.clone();
        let parent_dir = parent_dir.clone();
        move |text: &str| -> Result<String, Option<String>> {
            let valid = validate_entry_name(text).map_err(Some)?;
            if valid == original_name {
                return Err(None);
            }
            if parent_dir.join(&valid).exists() {
                return Err(Some(tr("An item with that name already exists").into_owned()));
            }
            Ok(valid)
        }
    };

    let validate_changed = validate_rename.clone();
    let rename_btn_ref = rename_btn.clone();
    let error_ref = error_lbl.clone();
    entry.connect_changed(move |e| match validate_changed(&e.text()) {
        Ok(_) => {
            rename_btn_ref.set_sensitive(true);
            error_ref.set_visible(false);
        }
        Err(Some(msg)) => {
            rename_btn_ref.set_sensitive(false);
            error_ref.set_text(&msg);
            error_ref.set_visible(true);
        }
        Err(None) => {
            rename_btn_ref.set_sensitive(false);
            error_ref.set_visible(false);
        }
    });

    let cb_slot = Rc::new(RefCell::new(Some(on_rename)));
    let submit = {
        let entry = entry.clone();
        let error_lbl = error_lbl.clone();
        let win_weak = win.downgrade();
        let cb_slot = Rc::clone(&cb_slot);
        let validate_submit = validate_rename;
        move || match validate_submit(&entry.text()) {
            Ok(new_name) => {
                if let Some(cb) = cb_slot.borrow_mut().take() {
                    cb(new_name);
                }
                if let Some(w) = win_weak.upgrade() {
                    w.close();
                }
            }
            Err(Some(msg)) => {
                error_lbl.set_text(&msg);
                error_lbl.set_visible(true);
            }
            Err(None) => {}
        }
    };

    let submit_btn = submit.clone();
    rename_btn.connect_clicked(move |_| submit_btn());
    entry.connect_activate(move |_| submit());

    win.present();
    let entry_focus = entry.clone();
    glib::idle_add_local_once(move || {
        entry_focus.grab_focus();
        entry_focus.select_region(0, stem_chars);
    });
}

pub fn show_compress_dialog(
    parent: &gtk::Window,
    dir: PathBuf,
    default_name: &str,
    on_confirm: Box<dyn FnOnce(PathBuf)>,
) {
    let title = tr("Compress");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 410, true);

    let name_lbl = gtk::Label::new(Some(&tr("Archive name:")));
    name_lbl.set_xalign(0.0);
    body.append(&name_lbl);

    let initial_archive = unique_archive_dest(&dir, default_name, ".zip")
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| archive_name_with_ext(default_name, ".zip"));
    let entry = gtk::Entry::new();
    entry.set_text(&initial_archive);
    body.append(&entry);

    let fmt_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let fmt_lbl = gtk::Label::new(Some(&tr("Format:")));
    fmt_lbl.set_xalign(0.0);
    fmt_lbl.set_hexpand(true);
    let formats = gtk::StringList::new(&[
        "ZIP (.zip)",
        "Tar GZip (.tar.gz)",
        "Tar XZ (.tar.xz)",
        "Tar Zstd (.tar.zst)",
        "7-Zip (.7z)",
    ]);
    let fmt_dropdown = gtk::DropDown::new(Some(formats), gtk::Expression::NONE);
    fmt_dropdown.set_selected(0);
    fmt_row.append(&fmt_lbl);
    fmt_row.append(&fmt_dropdown);
    body.append(&fmt_row);

    let error_lbl = gtk::Label::new(None);
    error_lbl.set_xalign(0.0);
    error_lbl.set_wrap(true);
    error_lbl.add_css_class("error");
    error_lbl.add_css_class("caption");
    error_lbl.set_visible(false);
    body.append(&error_lbl);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);
    let cancel_btn = gtk::Button::with_label(&tr("Cancel"));
    let compress_btn = gtk::Button::with_label(&tr("Compress"));
    compress_btn.add_css_class("suggested-action");
    btn_row.append(&cancel_btn);
    btn_row.append(&compress_btn);
    body.append(&btn_row);

    let win_weak = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_weak.upgrade() {
            w.close();
        }
    });

    let selected_ext = |idx: u32| -> &'static str {
        match idx {
            1 => ".tar.gz",
            2 => ".tar.xz",
            3 => ".tar.zst",
            4 => ".7z",
            _ => ".zip",
        }
    };

    let user_edited = Rc::new(Cell::new(false));
    let updating_programmatically = Rc::new(Cell::new(false));

    let entry_fmt = entry.clone();
    let dir_fmt = dir.clone();
    let base_stem = default_name.to_string();
    let user_edited_fmt = Rc::clone(&user_edited);
    let updating_fmt = Rc::clone(&updating_programmatically);
    fmt_dropdown.connect_selected_notify(move |dd| {
        let ext = selected_ext(dd.selected());
        let updated = if user_edited_fmt.get() {
            archive_name_with_ext(&entry_fmt.text(), ext)
        } else {
            let candidate = archive_name_with_ext(&base_stem, ext);
            if dir_fmt.join(&candidate).exists() {
                unique_archive_dest(&dir_fmt, &base_stem, ext)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or(candidate)
            } else {
                candidate
            }
        };
        updating_fmt.set(true);
        entry_fmt.set_text(&updated);
        updating_fmt.set(false);
    });

    let validate_archive = {
        let dir = dir.clone();
        let fmt_dropdown = fmt_dropdown.clone();
        move |text: &str| -> Result<PathBuf, String> {
            let valid = validate_entry_name(text)?;
            let ext = selected_ext(fmt_dropdown.selected());
            let final_name = if has_compress_extension(&valid) {
                valid
            } else {
                format!("{valid}{ext}")
            };
            let dest = dir.join(&final_name);
            if dest.exists() {
                return Err(tr("An archive with that name already exists").into_owned());
            }
            Ok(dest)
        }
    };

    let validate_changed = validate_archive.clone();
    let compress_btn_ref = compress_btn.clone();
    let error_ref = error_lbl.clone();
    let user_edited_chg = Rc::clone(&user_edited);
    let updating_chg = Rc::clone(&updating_programmatically);
    entry.connect_changed(move |e| {
        if !updating_chg.get() {
            user_edited_chg.set(true);
        }
        match validate_changed(&e.text()) {
            Ok(_) => {
                compress_btn_ref.set_sensitive(true);
                error_ref.set_visible(false);
            }
            Err(msg) => {
                compress_btn_ref.set_sensitive(false);
                error_ref.set_text(&msg);
                error_ref.set_visible(true);
            }
        }
    });
    if let Err(msg) = validate_archive(&entry.text()) {
        compress_btn.set_sensitive(false);
        error_lbl.set_text(&msg);
        error_lbl.set_visible(true);
    }

    let cb_slot = Rc::new(RefCell::new(Some(on_confirm)));
    let submit = {
        let entry = entry.clone();
        let error_lbl = error_lbl.clone();
        let win_weak = win.downgrade();
        let cb_slot = Rc::clone(&cb_slot);
        move || match validate_archive(&entry.text()) {
            Ok(dest) => {
                if let Some(cb) = cb_slot.borrow_mut().take() {
                    cb(dest);
                }
                if let Some(w) = win_weak.upgrade() {
                    w.close();
                }
            }
            Err(msg) => {
                error_lbl.set_text(&msg);
                error_lbl.set_visible(true);
            }
        }
    };

    let submit_btn = submit.clone();
    compress_btn.connect_clicked(move |_| submit_btn());
    entry.connect_activate(move |_| submit());

    win.present();
    let stem_len = strip_archive_suffix(&initial_archive).chars().count() as i32;
    let entry_focus = entry.clone();
    glib::idle_add_local_once(move || {
        entry_focus.grab_focus();
        entry_focus.select_region(0, stem_len);
    });
}

fn info_row(grid: &gtk::Grid, row: i32, label: &str, value_widget: &impl IsA<gtk::Widget>) {
    let k = gtk::Label::new(Some(label));
    k.set_xalign(1.0);
    k.set_valign(gtk::Align::Start);
    k.add_css_class("finder-muted");
    k.set_width_chars(13);
    grid.attach(&k, 0, row, 1, 1);
    grid.attach(value_widget, 1, row, 1, 1);
}

fn info_value_label(text: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(text));
    lbl.set_xalign(0.0);
    lbl.set_wrap(true);
    lbl.set_wrap_mode(pango::WrapMode::WordChar);
    lbl.set_selectable(true);
    lbl.set_hexpand(true);
    lbl
}

pub fn show_get_info_dialog(
    parent: Option<&gtk::Window>,
    paths: Vec<PathBuf>,
    tags: Rc<RefCell<TagManager>>,
    on_changed: Box<dyn Fn()>,
) {
    if paths.is_empty() {
        return;
    }

    let on_changed: Rc<Box<dyn Fn()>> = Rc::new(on_changed);
    let multi = paths.len() > 1;
    let first_path = &paths[0];

    let first_entry = stat_entry(first_path, &mut tags.borrow_mut()).ok();
    let first_lmeta = std::fs::symlink_metadata(first_path).ok();
    let first_meta = std::fs::metadata(first_path).ok();
    let is_symlink = first_lmeta
        .as_ref()
        .map(|m| m.file_type().is_symlink())
        .or_else(|| first_entry.as_ref().map(|e| e.is_symlink))
        .unwrap_or(false);
    let is_dir = first_meta
        .as_ref()
        .map(|m| m.is_dir())
        .or_else(|| first_lmeta.as_ref().map(|m| m.is_dir()))
        .or_else(|| first_entry.as_ref().map(|e| e.is_dir))
        .unwrap_or(false);

    let title_text = if multi {
        format!("{} {} — {}", paths.len(), tr("items"), tr("Get Info"))
    } else {
        let name = first_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_else(|| first_path.to_str().unwrap_or(""));
        format!("{name} — {}", tr("Get Info"))
    };

    let builder = adw::Window::builder()
        .title(&title_text)
        .default_width(400)
        .default_height(560);
    let win = if let Some(p) = parent {
        builder.transient_for(p).build()
    } else {
        builder.build()
    };

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 14);
    content.set_margin_top(14);
    content.set_margin_bottom(18);
    content.set_margin_start(16);
    content.set_margin_end(16);

    // Header summary card
    let header_card = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    header_card.add_css_class("finder-dialog-card");
    let icon_name = if multi {
        "document-multiple".to_string()
    } else if let Some(ref e) = first_entry {
        e.icon_name.clone()
    } else if is_dir {
        "folder".to_string()
    } else {
        "text-x-generic".to_string()
    };
    let icon_img = gtk::Image::from_icon_name(&icon_name);
    icon_img.set_pixel_size(48);
    header_card.append(&icon_img);

    let summary_vbox = gtk::Box::new(gtk::Orientation::Vertical, 3);
    summary_vbox.set_hexpand(true);
    summary_vbox.set_valign(gtk::Align::Center);
    let display_name = if multi {
        format!("{} {}", paths.len(), tr("items"))
    } else {
        first_entry
            .as_ref()
            .map(|e| e.name.clone())
            .unwrap_or_else(|| {
                first_path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| first_path.display().to_string())
            })
    };
    let name_lbl = gtk::Label::new(Some(&display_name));
    name_lbl.set_xalign(0.0);
    name_lbl.set_wrap(true);
    name_lbl.add_css_class("title-3");
    summary_vbox.append(&name_lbl);

    let mime_str = if multi {
        tr("Multiple Items").into_owned()
    } else if let Some(ref e) = first_entry {
        if e.mime_type.is_empty() {
            gio::content_type_guess(Some(first_path), &[]).0.to_string()
        } else {
            e.mime_type.clone()
        }
    } else if is_dir {
        "inode/directory".to_string()
    } else {
        gio::content_type_guess(Some(first_path), &[]).0.to_string()
    };
    let mime_lbl = gtk::Label::new(Some(&mime_str));
    mime_lbl.set_xalign(0.0);
    mime_lbl.add_css_class("finder-muted");
    summary_vbox.append(&mime_lbl);

    let initial_size_text = if !multi && !is_dir {
        let bytes = first_lmeta
            .as_ref()
            .map(|m| m.len())
            .or_else(|| first_entry.as_ref().map(|e| e.size))
            .unwrap_or(0);
        format_size(bytes)
    } else {
        tr("Calculating…").into_owned()
    };
    let header_size_lbl = gtk::Label::new(Some(&initial_size_text));
    header_size_lbl.set_xalign(0.0);
    header_size_lbl.add_css_class("caption");
    summary_vbox.append(&header_size_lbl);
    header_card.append(&summary_vbox);
    content.append(&header_card);

    // General metadata grid
    let meta_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    meta_card.add_css_class("finder-dialog-card");
    let meta_title = gtk::Label::new(Some(&tr("General")));
    meta_title.set_xalign(0.0);
    meta_title.add_css_class("heading");
    meta_card.append(&meta_title);

    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(6);

    let kind_text = if multi {
        format!("{} ({})", tr("Multiple items"), paths.len())
    } else if let Some(ref e) = first_entry {
        if e.kind_label.is_empty() {
            gio::content_type_get_description(&mime_str).to_string()
        } else {
            e.kind_label.clone()
        }
    } else if is_dir {
        tr("Folder").into_owned()
    } else {
        gio::content_type_get_description(&mime_str).to_string()
    };

    let size_val_lbl = info_value_label(&initial_size_text);
    let location_text = if multi {
        let parents: std::collections::HashSet<PathBuf> = paths
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        if parents.len() == 1 {
            parents.into_iter().next().unwrap().display().to_string()
        } else {
            tr("Multiple locations").into_owned()
        }
    } else {
        first_path
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/".to_string())
    };

    let created_secs = first_lmeta
        .as_ref()
        .map(|m| system_time_to_secs(m.created()))
        .filter(|&s| s > 0)
        .or_else(|| first_entry.as_ref().map(|e| e.created_secs))
        .unwrap_or(0);
    let modified_secs = first_lmeta
        .as_ref()
        .map(|m| system_time_to_secs(m.modified()))
        .filter(|&s| s > 0)
        .or_else(|| first_entry.as_ref().map(|e| e.modified_secs))
        .unwrap_or(0);
    let accessed_secs = first_lmeta
        .as_ref()
        .map(|m| system_time_to_secs(m.accessed()))
        .filter(|&s| s > 0)
        .or_else(|| first_entry.as_ref().map(|e| e.accessed_secs))
        .unwrap_or(0);

    let fmt_ts = |s: i64| -> String {
        if s > 0 {
            format_timestamp(s)
        } else {
            "--".to_string()
        }
    };

    let mut row = 0;
    info_row(&grid, row, &format!("{}:", tr("Kind")), &info_value_label(&kind_text));
    row += 1;
    info_row(&grid, row, &format!("{}:", tr("Size")), &size_val_lbl);
    row += 1;
    info_row(&grid, row, &format!("{}:", tr("Where")), &info_value_label(&location_text));
    row += 1;
    info_row(&grid, row, &format!("{}:", tr("Created")), &info_value_label(&fmt_ts(created_secs)));
    row += 1;
    info_row(&grid, row, &format!("{}:", tr("Modified")), &info_value_label(&fmt_ts(modified_secs)));
    row += 1;
    info_row(&grid, row, &format!("{}:", tr("Accessed")), &info_value_label(&fmt_ts(accessed_secs)));
    row += 1;

    if !multi && is_symlink {
        let target = std::fs::read_link(first_path)
            .ok()
            .or_else(|| first_entry.as_ref().and_then(|e| e.symlink_target.clone()))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "--".to_string());
        info_row(&grid, row, &format!("{}:", tr("Original")), &info_value_label(&target));
    }

    meta_card.append(&grid);
    content.append(&meta_card);

    // Tags card (7 interactive color tag pills)
    let tags_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    tags_card.add_css_class("finder-dialog-card");
    let tags_title = gtk::Label::new(Some(&tr("Tags")));
    tags_title.set_xalign(0.0);
    tags_title.add_css_class("heading");
    tags_card.append(&tags_title);

    let tag_flow = gtk::FlowBox::new();
    tag_flow.set_selection_mode(gtk::SelectionMode::None);
    tag_flow.set_max_children_per_line(4);
    tag_flow.set_row_spacing(6);
    tag_flow.set_column_spacing(6);
    tag_flow.set_homogeneous(false);

    let init_guard = Rc::new(Cell::new(true));
    let tag_defs = tags.borrow().all_tag_defs();
    for def in tag_defs {
        let pill = gtk::ToggleButton::new();
        pill.add_css_class("tag-pill");

        let pill_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("tag-dot");
        dot.add_css_class(tag_dot_css_class(def.name));
        dot.set_valign(gtk::Align::Center);
        let lbl = gtk::Label::new(Some(&tr(def.name)));
        pill_box.append(&dot);
        pill_box.append(&lbl);
        pill.set_child(Some(&pill_box));

        let active = paths
            .iter()
            .all(|p| tags.borrow().has_tag(p, def.name));
        pill.set_active(active);
        if active {
            pill.add_css_class("tag-pill-active");
        }

        let tags_ref = Rc::clone(&tags);
        let paths_ref = paths.clone();
        let on_changed_ref = Rc::clone(&on_changed);
        let guard_ref = Rc::clone(&init_guard);
        let tag_name = def.name;
        pill.connect_toggled(move |btn| {
            if guard_ref.get() {
                return;
            }
            let enable = btn.is_active();
            if enable {
                btn.add_css_class("tag-pill-active");
            } else {
                btn.remove_css_class("tag-pill-active");
            }
            {
                let mut mgr = tags_ref.borrow_mut();
                for p in &paths_ref {
                    if enable {
                        mgr.add_tag(p, tag_name);
                    } else {
                        mgr.remove_tag(p, tag_name);
                    }
                }
                mgr.save();
            }
            on_changed_ref();
        });

        tag_flow.insert(&pill, -1);
    }
    init_guard.set(false);
    tags_card.append(&tag_flow);
    content.append(&tags_card);

    // Permissions card (Read/Write & Executable switches via chmod)
    if !is_symlink || multi {
        let perm_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        perm_card.add_css_class("finder-dialog-card");

        let mode = first_lmeta
            .as_ref()
            .map(|m| m.permissions().mode() & 0o7777)
            .unwrap_or(0o644);

        let perm_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let perm_title = gtk::Label::new(Some(&tr("Permissions")));
        perm_title.set_xalign(0.0);
        perm_title.set_hexpand(true);
        perm_title.add_css_class("heading");
        let mode_lbl = gtk::Label::new(Some(&format!(
            "{} ({:04o})",
            format_mode_rwx(mode),
            mode & 0o777
        )));
        mode_lbl.add_css_class("finder-muted");
        perm_head.append(&perm_title);
        perm_head.append(&mode_lbl);
        perm_card.append(&perm_head);

        let perm_err_lbl = gtk::Label::new(None);
        perm_err_lbl.set_xalign(0.0);
        perm_err_lbl.set_wrap(true);
        perm_err_lbl.add_css_class("error");
        perm_err_lbl.add_css_class("caption");
        perm_err_lbl.set_visible(false);

        let add_perm_switch = |label: &str, bit: u32, initial: bool| {
            let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let lbl = gtk::Label::new(Some(label));
            lbl.set_xalign(0.0);
            lbl.set_hexpand(true);
            let sw = gtk::Switch::new();
            sw.set_active(initial);
            sw.set_valign(gtk::Align::Center);
            row_box.append(&lbl);
            row_box.append(&sw);
            perm_card.append(&row_box);

            let paths_ref = paths.clone();
            let on_changed_ref = Rc::clone(&on_changed);
            let mode_lbl_ref = mode_lbl.clone();
            let err_ref = perm_err_lbl.clone();
            let revert_guard = Rc::new(Cell::new(false));
            sw.connect_state_set(move |switch, desired| {
                if revert_guard.get() {
                    return glib::Propagation::Proceed;
                }
                let mut last_mode = None;
                for p in &paths_ref {
                    let cur_mode = match std::fs::symlink_metadata(p) {
                        Ok(m) => {
                            if m.file_type().is_symlink() {
                                continue;
                            }
                            m.permissions().mode()
                        }
                        Err(e) => {
                            err_ref.set_text(&e.to_string());
                            err_ref.set_visible(true);
                            revert_guard.set(true);
                            switch.set_active(!desired);
                            revert_guard.set(false);
                            return glib::Propagation::Stop;
                        }
                    };
                    let updated = if desired {
                        cur_mode | bit
                    } else {
                        cur_mode & !bit
                    };
                    if let Err(e) = std::fs::set_permissions(p, Permissions::from_mode(updated)) {
                        err_ref.set_text(&e.to_string());
                        err_ref.set_visible(true);
                        revert_guard.set(true);
                        switch.set_active(!desired);
                        revert_guard.set(false);
                        return glib::Propagation::Stop;
                    }
                    last_mode = Some(updated);
                }
                err_ref.set_visible(false);
                if let Some(m) = last_mode {
                    mode_lbl_ref.set_text(&format!("{} ({:04o})", format_mode_rwx(m), m & 0o777));
                }
                on_changed_ref();
                glib::Propagation::Proceed
            });
        };

        add_perm_switch(&tr("Read & Write"), 0o200, (mode & 0o200) != 0);
        add_perm_switch(&tr("Allow executing file as program"), 0o100, (mode & 0o100) != 0);
        perm_card.append(&perm_err_lbl);
        content.append(&perm_card);
    }

    scroll.set_child(Some(&content));
    toolbar.set_content(Some(&scroll));
    win.set_content(Some(&toolbar));
    attach_escape_close(&win);

    // Background thread calculation for folder / multi-item total size
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_on_close = Arc::clone(&cancel_flag);
    win.connect_close_request(move |_| {
        cancel_on_close.store(true, Ordering::Relaxed);
        glib::Propagation::Proceed
    });

    if multi || is_dir {
        let paths_bg = paths.clone();
        let cancel_bg = Arc::clone(&cancel_flag);
        let size_lbl_weak = size_val_lbl.downgrade();
        let header_size_weak = header_size_lbl.downgrade();
        let fallback_bytes = first_lmeta.as_ref().map(|m| m.len()).unwrap_or(0);
        glib::spawn_future_local(async move {
            let Ok((total_bytes, item_count)) =
                gio::spawn_blocking(move || compute_total_size(&paths_bg, &cancel_bg)).await
            else {
                return;
            };
            if cancel_flag.load(Ordering::Relaxed) {
                return;
            }
            let text = if item_count > 0 || total_bytes > 0 {
                format!("{} ({})", format_size(total_bytes), format_item_count(item_count))
            } else if !multi && !is_dir {
                format_size(fallback_bytes)
            } else {
                format!("{} ({})", format_size(0), format_item_count(0))
            };
            if let Some(lbl) = size_lbl_weak.upgrade() {
                lbl.set_text(&text);
            }
            if let Some(lbl) = header_size_weak.upgrade() {
                lbl.set_text(&text);
            }
        });
    }

    win.present();
}

pub fn show_open_with_dialog(
    parent: &gtk::Window,
    paths: Vec<PathBuf>,
    on_launched: Box<dyn FnOnce()>,
) {
    let title = tr("Open With");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 420, true);

    let mime = paths
        .first()
        .map(|p| {
            if p.is_dir() {
                "inode/directory".to_string()
            } else {
                gio::content_type_guess(Some(p), &[]).0.to_string()
            }
        })
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let header_lbl = gtk::Label::new(Some(&format!("{} ({})", tr("Choose an application"), mime)));
    header_lbl.set_xalign(0.0);
    header_lbl.set_wrap(true);
    body.append(&header_lbl);

    let mut apps = apps_for_mime(&mime);
    if apps.is_empty() {
        let mut seen = std::collections::HashSet::new();
        for (idx, info) in gio::AppInfo::recommended_for_type(&mime)
            .into_iter()
            .chain(gio::AppInfo::all_for_type(&mime))
            .enumerate()
        {
            if let Some(id) = info.id() {
                let id_str = id.to_string();
                if seen.insert(id_str.clone()) {
                    let icon_name = info
                        .icon()
                        .and_then(|i| gio::prelude::IconExt::to_string(&i))
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "application-x-executable".to_string());
                    apps.push(finder_ops::AppEntry {
                        id: id_str,
                        name: info.display_name().to_string(),
                        icon_name,
                        is_default: idx == 0,
                    });
                }
            }
        }
    }

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_min_content_height(240);
    scroll.set_max_content_height(320);
    scroll.set_vexpand(true);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.add_css_class("boxed-list");

    let app_ids: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    for app in &apps {
        let row = gtk::ListBoxRow::new();
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        hbox.set_margin_top(8);
        hbox.set_margin_bottom(8);
        hbox.set_margin_start(10);
        hbox.set_margin_end(10);

        let img = gtk::Image::from_icon_name(&app.icon_name);
        img.set_pixel_size(24);
        hbox.append(&img);

        let name_lbl = gtk::Label::new(Some(&app.name));
        name_lbl.set_xalign(0.0);
        name_lbl.set_hexpand(true);
        hbox.append(&name_lbl);

        if app.is_default {
            let def_lbl = gtk::Label::new(Some(&tr("Default")));
            def_lbl.add_css_class("finder-muted");
            hbox.append(&def_lbl);
        }

        row.set_child(Some(&hbox));
        list.append(&row);
        app_ids.borrow_mut().push(app.id.clone());
    }

    if let Some(first_row) = list.row_at_index(0) {
        list.select_row(Some(&first_row));
    } else {
        let empty_lbl = gtk::Label::new(Some(&tr("No applications found for this file type.")));
        empty_lbl.set_margin_top(24);
        empty_lbl.set_margin_bottom(24);
        empty_lbl.add_css_class("finder-muted");
        list.set_placeholder(Some(&empty_lbl));
    }

    scroll.set_child(Some(&list));
    body.append(&scroll);

    let error_lbl = gtk::Label::new(None);
    error_lbl.set_xalign(0.0);
    error_lbl.set_wrap(true);
    error_lbl.add_css_class("error");
    error_lbl.add_css_class("caption");
    error_lbl.set_visible(false);
    body.append(&error_lbl);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    let cancel_btn = gtk::Button::with_label(&tr("Cancel"));
    let open_btn = gtk::Button::with_label(&tr("Open"));
    open_btn.add_css_class("suggested-action");
    open_btn.set_sensitive(!apps.is_empty());
    btn_row.append(&cancel_btn);
    btn_row.append(&open_btn);
    body.append(&btn_row);

    let win_weak = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_weak.upgrade() {
            w.close();
        }
    });

    let cb_slot = Rc::new(RefCell::new(Some(on_launched)));
    let launch_selected = {
        let list = list.clone();
        let app_ids = Rc::clone(&app_ids);
        let paths = paths;
        let error_lbl = error_lbl;
        let win_weak = win.downgrade();
        let cb_slot = Rc::clone(&cb_slot);
        move || {
            let Some(row) = list.selected_row() else {
                return;
            };
            let idx = row.index() as usize;
            let Some(app_id) = app_ids.borrow().get(idx).cloned() else {
                return;
            };
            match launch_app_on_paths(&app_id, &paths) {
                Ok(()) => {
                    if let Some(cb) = cb_slot.borrow_mut().take() {
                        cb();
                    }
                    if let Some(w) = win_weak.upgrade() {
                        w.close();
                    }
                }
                Err(err) => {
                    error_lbl.set_text(&err.to_string());
                    error_lbl.set_visible(true);
                }
            }
        }
    };

    let launch_btn = launch_selected.clone();
    open_btn.connect_clicked(move |_| launch_btn());
    list.connect_row_activated(move |_, _| launch_selected());

    win.present();
}

pub fn show_connect_server_dialog(parent: &gtk::Window, on_connect: Box<dyn FnOnce(String)>) {
    let title = tr("Connect to Server");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 440, true);

    let prompt_lbl = gtk::Label::new(Some(&tr("Server Address:")));
    prompt_lbl.set_xalign(0.0);
    body.append(&prompt_lbl);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("smb://server/share"));
    body.append(&entry);

    let schemes_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    for scheme in ["smb://", "sftp://", "davs://", "ftp://", "nfs://"] {
        let chip = gtk::Button::with_label(scheme);
        chip.add_css_class("pill");
        chip.add_css_class("caption");
        let entry_ref = entry.clone();
        chip.connect_clicked(move |_| {
            let cur = entry_ref.text().to_string();
            let rest = cur
                .split_once("://")
                .map(|(_, r)| r)
                .unwrap_or(cur.as_str());
            let next = format!("{scheme}{rest}");
            entry_ref.set_text(&next);
            entry_ref.grab_focus();
            entry_ref.set_position(-1);
        });
        schemes_row.append(&chip);
    }
    body.append(&schemes_row);

    let error_lbl = gtk::Label::new(None);
    error_lbl.set_xalign(0.0);
    error_lbl.set_wrap(true);
    error_lbl.add_css_class("error");
    error_lbl.add_css_class("caption");
    error_lbl.set_visible(false);
    body.append(&error_lbl);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);
    let cancel_btn = gtk::Button::with_label(&tr("Cancel"));
    let connect_btn = gtk::Button::with_label(&tr("Connect"));
    connect_btn.add_css_class("suggested-action");
    connect_btn.set_sensitive(false);
    btn_row.append(&cancel_btn);
    btn_row.append(&connect_btn);
    body.append(&btn_row);

    let win_weak = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_weak.upgrade() {
            w.close();
        }
    });

    let connect_btn_ref = connect_btn.clone();
    let error_ref = error_lbl.clone();
    entry.connect_changed(move |e| match validate_server_url(&e.text()) {
        Ok(_) => {
            connect_btn_ref.set_sensitive(true);
            error_ref.set_visible(false);
        }
        Err(_) => {
            connect_btn_ref.set_sensitive(false);
        }
    });

    let cb_slot = Rc::new(RefCell::new(Some(on_connect)));
    let submit = {
        let entry = entry.clone();
        let error_lbl = error_lbl.clone();
        let win_weak = win.downgrade();
        let cb_slot = Rc::clone(&cb_slot);
        move || match validate_server_url(&entry.text()) {
            Ok(url) => {
                if let Some(cb) = cb_slot.borrow_mut().take() {
                    cb(url);
                }
                if let Some(w) = win_weak.upgrade() {
                    w.close();
                }
            }
            Err(msg) => {
                error_lbl.set_text(&msg);
                error_lbl.set_visible(true);
            }
        }
    };

    let submit_btn = submit.clone();
    connect_btn.connect_clicked(move |_| submit_btn());
    entry.connect_activate(move |_| submit());

    win.present();
    let entry_focus = entry.clone();
    glib::idle_add_local_once(move || {
        entry_focus.grab_focus();
    });
}

pub fn show_go_to_folder_dialog(
    parent: &gtk::Window,
    current_dir: &Path,
    on_go: Box<dyn FnOnce(PathBuf)>,
) {
    let title = tr("Go to Folder");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 440, true);
    let current_dir = current_dir.to_path_buf();

    let prompt_lbl = gtk::Label::new(Some(&tr("Go to the folder:")));
    prompt_lbl.set_xalign(0.0);
    body.append(&prompt_lbl);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some(&tr("Enter a path, e.g. ~/Documents")));
    entry.set_text(&current_dir.display().to_string());
    body.append(&entry);

    let hint_lbl = gtk::Label::new(Some(&tr("Enter a path, e.g. ~/Documents")));
    hint_lbl.set_xalign(0.0);
    hint_lbl.set_wrap(true);
    hint_lbl.add_css_class("finder-muted");
    hint_lbl.add_css_class("caption");
    body.append(&hint_lbl);

    let error_lbl = gtk::Label::new(None);
    error_lbl.set_xalign(0.0);
    error_lbl.set_wrap(true);
    error_lbl.add_css_class("error");
    error_lbl.add_css_class("caption");
    error_lbl.set_visible(false);
    body.append(&error_lbl);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);
    let cancel_btn = gtk::Button::with_label(&tr("Cancel"));
    let go_btn = gtk::Button::with_label(&tr("Go"));
    go_btn.add_css_class("suggested-action");
    btn_row.append(&cancel_btn);
    btn_row.append(&go_btn);
    body.append(&btn_row);

    let win_weak = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_weak.upgrade() {
            w.close();
        }
    });

    // Tab completion inside Entry (Capture phase intercepts Tab before focus moves)
    let tab_ctrl = gtk::EventControllerKey::new();
    tab_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
    let entry_tab = entry.clone();
    let hint_tab = hint_lbl.clone();
    let dir_tab = current_dir.clone();
    tab_ctrl.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Tab {
            let text = entry_tab.text().to_string();
            let (completed, matches) = complete_directory_prefix(&text, &dir_tab);
            if let Some(next) = completed {
                entry_tab.set_text(&next);
                entry_tab.set_position(-1);
                if matches.len() > 1 {
                    let preview: Vec<&str> = matches.iter().take(5).map(String::as_str).collect();
                    let extra = if matches.len() > 5 { ", …" } else { "" };
                    hint_tab.set_text(&format!("{}{}", preview.join(", "), extra));
                } else if let Some(only) = matches.first() {
                    hint_tab.set_text(only);
                }
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    entry.add_controller(tab_ctrl);

    let cb_slot = Rc::new(RefCell::new(Some(on_go)));
    let submit = {
        let entry = entry.clone();
        let error_lbl = error_lbl.clone();
        let win_weak = win.downgrade();
        let cb_slot = Rc::clone(&cb_slot);
        move || {
            let target = expand_tilde_and_resolve(&entry.text(), &current_dir);
            if !target.is_dir() {
                error_lbl.set_text(&tr("Folder not found."));
                error_lbl.set_visible(true);
                return;
            }
            if let Some(cb) = cb_slot.borrow_mut().take() {
                cb(target);
            }
            if let Some(w) = win_weak.upgrade() {
                w.close();
            }
        }
    };

    let submit_btn = submit.clone();
    go_btn.connect_clicked(move |_| submit_btn());
    entry.connect_activate(move |_| submit());

    win.present();
    let entry_focus = entry.clone();
    glib::idle_add_local_once(move || {
        entry_focus.grab_focus();
        entry_focus.select_region(0, -1);
    });
}

pub fn show_view_options_dialog(
    parent: &gtk::Window,
    prefs: Rc<RefCell<FinderPrefs>>,
    on_changed: Rc<dyn Fn()>,
) {
    let title = tr("View Options");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 360, false);

    let guard = Rc::new(Cell::new(true));
    let snapshot = prefs.borrow().clone();

    let add_row = |label_text: &str, control: &gtk::Widget| {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let lbl = gtk::Label::new(Some(label_text));
        lbl.set_xalign(0.0);
        lbl.set_hexpand(true);
        row.append(&lbl);
        row.append(control);
        body.append(&row);
    };

    // View mode dropdown
    let view_list = gtk::StringList::new(&[&tr("Icons"), &tr("List"), &tr("Columns")]);
    let view_dd = gtk::DropDown::new(Some(view_list), gtk::Expression::NONE);
    view_dd.set_selected(match snapshot.view_mode {
        ViewMode::Icons => 0,
        ViewMode::List => 1,
        ViewMode::Columns => 2,
    });
    add_row(&tr("View"), view_dd.upcast_ref());

    // Icon size scale 40..=140
    let size_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let size_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 40.0, 140.0, 4.0);
    size_scale.set_width_request(150);
    size_scale.set_value(snapshot.icon_size.clamp(40, 140) as f64);
    let size_val_lbl = gtk::Label::new(Some(&format!("{} px", snapshot.icon_size)));
    size_val_lbl.set_width_chars(6);
    size_val_lbl.add_css_class("finder-muted");
    size_box.append(&size_scale);
    size_box.append(&size_val_lbl);
    add_row(&tr("Icon size"), size_box.upcast_ref());

    // Sort key dropdown
    let sort_list = gtk::StringList::new(&[
        &tr("Name"),
        &tr("Date Modified"),
        &tr("Size"),
        &tr("Kind"),
    ]);
    let sort_dd = gtk::DropDown::new(Some(sort_list), gtk::Expression::NONE);
    sort_dd.set_selected(match snapshot.sort_key {
        SortKey::Name => 0,
        SortKey::DateModified => 1,
        SortKey::Size => 2,
        SortKey::Kind => 3,
    });
    add_row(&tr("Sort by"), sort_dd.upcast_ref());

    // Switches
    let desc_sw = gtk::Switch::new();
    desc_sw.set_active(snapshot.sort_order == SortOrder::Descending);
    add_row(&tr("Descending order"), desc_sw.upcast_ref());

    let folders_sw = gtk::Switch::new();
    folders_sw.set_active(snapshot.folders_first);
    add_row(&tr("Keep folders on top"), folders_sw.upcast_ref());

    let hidden_sw = gtk::Switch::new();
    hidden_sw.set_active(snapshot.show_hidden);
    add_row(&tr("Show Hidden Files"), hidden_sw.upcast_ref());

    guard.set(false);

    let commit = {
        let prefs = Rc::clone(&prefs);
        let on_changed = Rc::clone(&on_changed);
        let guard = Rc::clone(&guard);
        move |update: Box<dyn FnOnce(&mut FinderPrefs)>| {
            if guard.get() {
                return;
            }
            {
                let mut p = prefs.borrow_mut();
                update(&mut p);
            }
            let _ = prefs.borrow().save();
            on_changed();
        }
    };

    let commit_view = commit.clone();
    view_dd.connect_selected_notify(move |dd| {
        let mode = match dd.selected() {
            1 => ViewMode::List,
            2 => ViewMode::Columns,
            _ => ViewMode::Icons,
        };
        commit_view(Box::new(move |p| p.view_mode = mode));
    });

    let commit_size = commit.clone();
    let size_lbl_ref = size_val_lbl;
    size_scale.connect_value_changed(move |sc| {
        let px = (sc.value().round() as u32).clamp(40, 140);
        size_lbl_ref.set_text(&format!("{px} px"));
        commit_size(Box::new(move |p| p.icon_size = px));
    });

    let commit_sort = commit.clone();
    sort_dd.connect_selected_notify(move |dd| {
        let key = match dd.selected() {
            1 => SortKey::DateModified,
            2 => SortKey::Size,
            3 => SortKey::Kind,
            _ => SortKey::Name,
        };
        commit_sort(Box::new(move |p| p.sort_key = key));
    });

    let commit_desc = commit.clone();
    desc_sw.connect_active_notify(move |sw| {
        let order = if sw.is_active() {
            SortOrder::Descending
        } else {
            SortOrder::Ascending
        };
        commit_desc(Box::new(move |p| p.sort_order = order));
    });

    let commit_folders = commit.clone();
    folders_sw.connect_active_notify(move |sw| {
        let v = sw.is_active();
        commit_folders(Box::new(move |p| p.folders_first = v));
    });

    let commit_hidden = commit;
    hidden_sw.connect_active_notify(move |sw| {
        let v = sw.is_active();
        commit_hidden(Box::new(move |p| p.show_hidden = v));
    });

    win.present();
}

pub fn show_preferences_dialog(
    parent: &gtk::Window,
    prefs: Rc<RefCell<FinderPrefs>>,
    on_changed: Rc<dyn Fn()>,
) {
    let title = tr("Preferences");
    let win = adw::Window::builder()
        .title(&*title)
        .transient_for(parent)
        .default_width(500)
        .default_height(520)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    toolbar.add_top_bar(&header);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

    let page = adw::PreferencesPage::new();
    let guard = Rc::new(Cell::new(true));
    let snapshot = prefs.borrow().clone();

    let general_group = adw::PreferencesGroup::builder()
        .title(&*tr("General"))
        .build();

    let tabs_row = adw::SwitchRow::builder()
        .title(&*tr("Open folders in tabs instead of new windows"))
        .active(snapshot.open_folders_in_tabs)
        .build();
    general_group.add(&tabs_row);

    // Default folder selector row
    let dirs = user_dirs();
    let default_options: Vec<(String, Option<PathBuf>)> = vec![
        (tr("Home").into_owned(), Some(dirs.home.clone())),
        (tr("Desktop").into_owned(), Some(dirs.desktop.clone())),
        (tr("Documents").into_owned(), Some(dirs.documents.clone())),
        (tr("Downloads").into_owned(), Some(dirs.downloads.clone())),
        (tr("Custom...").into_owned(), None),
    ];
    let labels: Vec<&str> = default_options.iter().map(|(l, _)| l.as_str()).collect();
    let folder_model = gtk::StringList::new(&labels);
    let folder_dd = gtk::DropDown::new(Some(folder_model), gtk::Expression::NONE);
    folder_dd.set_valign(gtk::Align::Center);

    let initial_idx = match snapshot.default_folder.as_ref() {
        None => 0,
        Some(p) if *p == dirs.home => 0,
        Some(p) if *p == dirs.desktop => 1,
        Some(p) if *p == dirs.documents => 2,
        Some(p) if *p == dirs.downloads => 3,
        Some(_) => 4,
    };
    folder_dd.set_selected(initial_idx);

    let folder_subtitle = snapshot
        .default_folder
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| dirs.home.display().to_string());
    let default_folder_row = adw::ActionRow::builder()
        .title(&*tr("New Files(RS) windows show"))
        .subtitle(&folder_subtitle)
        .build();
    default_folder_row.add_suffix(&folder_dd);
    general_group.add(&default_folder_row);
    page.add(&general_group);

    let bars_group = adw::PreferencesGroup::builder()
        .title(&*tr("Appearance"))
        .build();

    let sidebar_row = adw::SwitchRow::builder()
        .title(&*tr("Show Sidebar"))
        .active(snapshot.show_sidebar)
        .build();
    let pathbar_row = adw::SwitchRow::builder()
        .title(&*tr("Show Path Bar"))
        .active(snapshot.show_path_bar)
        .build();
    let statusbar_row = adw::SwitchRow::builder()
        .title(&*tr("Show Status Bar"))
        .active(snapshot.show_status_bar)
        .build();
    let preview_row = adw::SwitchRow::builder()
        .title(&*tr("Show Preview Pane"))
        .active(snapshot.show_preview_pane)
        .build();
    bars_group.add(&sidebar_row);
    bars_group.add(&pathbar_row);
    bars_group.add(&statusbar_row);
    bars_group.add(&preview_row);
    page.add(&bars_group);

    let advanced_group = adw::PreferencesGroup::builder()
        .title(&*tr("Advanced"))
        .build();
    let confirm_trash_row = adw::SwitchRow::builder()
        .title(&*tr("Show warning before emptying the Trash"))
        .active(snapshot.confirm_empty_trash)
        .build();
    let confirm_perm_row = adw::SwitchRow::builder()
        .title(&*tr("Show warning before deleting permanently"))
        .active(snapshot.confirm_delete_permanently)
        .build();
    let search_contents_row = adw::SwitchRow::builder()
        .title(&*tr("Search file contents by default"))
        .active(snapshot.search_contents_default)
        .build();
    advanced_group.add(&confirm_trash_row);
    advanced_group.add(&confirm_perm_row);
    advanced_group.add(&search_contents_row);
    page.add(&advanced_group);

    guard.set(false);

    let commit = {
        let prefs = Rc::clone(&prefs);
        let on_changed = Rc::clone(&on_changed);
        let guard = Rc::clone(&guard);
        move |update: Box<dyn FnOnce(&mut FinderPrefs)>| {
            if guard.get() {
                return;
            }
            {
                let mut p = prefs.borrow_mut();
                update(&mut p);
            }
            let _ = prefs.borrow().save();
            on_changed();
        }
    };

    let bind_switch = |row: &adw::SwitchRow, setter: fn(&mut FinderPrefs, bool)| {
        let commit_ref = commit.clone();
        row.connect_active_notify(move |r| {
            let v = r.is_active();
            commit_ref(Box::new(move |p| setter(p, v)));
        });
    };

    bind_switch(&tabs_row, |p, v| p.open_folders_in_tabs = v);
    bind_switch(&sidebar_row, |p, v| p.show_sidebar = v);
    bind_switch(&pathbar_row, |p, v| p.show_path_bar = v);
    bind_switch(&statusbar_row, |p, v| p.show_status_bar = v);
    bind_switch(&preview_row, |p, v| p.show_preview_pane = v);
    bind_switch(&confirm_trash_row, |p, v| p.confirm_empty_trash = v);
    bind_switch(&confirm_perm_row, |p, v| p.confirm_delete_permanently = v);
    bind_switch(&search_contents_row, |p, v| p.search_contents_default = v);

    let commit_folder = commit;
    let guard_folder = Rc::clone(&guard);
    let win_weak = win.downgrade();
    let row_ref = default_folder_row.clone();
    folder_dd.connect_selected_notify(move |dd| {
        if guard_folder.get() {
            return;
        }
        let idx = dd.selected() as usize;
        if let Some((_, Some(chosen_path))) = default_options.get(idx) {
            let p = chosen_path.clone();
            row_ref.set_subtitle(&p.display().to_string());
            commit_folder(Box::new(move |prefs_mut| {
                prefs_mut.default_folder = Some(p);
            }));
        } else if let Some(w) = win_weak.upgrade() {
            let fd = gtk::FileDialog::builder()
                .title(&*tr("Choose Default Folder"))
                .modal(true)
                .build();
            let row_cb = row_ref.clone();
            let commit_cb = commit_folder.clone();
            fd.select_folder(Some(&w), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        row_cb.set_subtitle(&path.display().to_string());
                        commit_cb(Box::new(move |prefs_mut| {
                            prefs_mut.default_folder = Some(path);
                        }));
                    }
                }
            });
        }
    });

    scroll.set_child(Some(&page));
    toolbar.set_content(Some(&scroll));
    win.set_content(Some(&toolbar));
    attach_escape_close(&win);
    win.present();
}

pub fn show_conflict_dialog(
    parent: &gtk::Window,
    src: &Path,
    dst: &Path,
    on_choice: Box<dyn FnOnce(ConflictResolution, bool)>,
) {
    let title = tr("File Conflict");
    let (win, _header, body) = build_dialog_window(Some(parent), &title, 440, true);

    let name = dst
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| dst.display().to_string());

    let heading = gtk::Label::new(Some(&format!(
        "\"{}\": {}",
        name,
        tr("An item with this name already exists in the destination.")
    )));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    heading.add_css_class("heading");
    body.append(&heading);

    let describe_meta = |prefix: &str, p: &Path| -> String {
        if let Ok(m) = std::fs::metadata(p) {
            let mtime = system_time_to_secs(m.modified());
            let ts = if mtime > 0 {
                format_timestamp(mtime)
            } else {
                "--".to_string()
            };
            format!("{prefix}: {}  ({ts})", format_size(m.len()))
        } else {
            format!("{prefix}: {}", p.display())
        }
    };

    let info_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    info_box.add_css_class("finder-dialog-card");
    let src_lbl = gtk::Label::new(Some(&describe_meta(&tr("Source"), src)));
    src_lbl.set_xalign(0.0);
    src_lbl.set_wrap(true);
    let dst_lbl = gtk::Label::new(Some(&describe_meta(&tr("Existing"), dst)));
    dst_lbl.set_xalign(0.0);
    dst_lbl.set_wrap(true);
    info_box.append(&src_lbl);
    info_box.append(&dst_lbl);
    body.append(&info_box);

    let apply_all_chk = gtk::CheckButton::with_label(&tr("Apply to all duplicate items."));
    body.append(&apply_all_chk);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);

    let skip_btn = gtk::Button::with_label(&tr("Skip"));
    let keep_both_btn = gtk::Button::with_label(&tr("Keep Both"));
    let replace_btn = gtk::Button::with_label(&tr("Replace"));
    replace_btn.add_css_class("destructive-action");

    btn_row.append(&skip_btn);
    btn_row.append(&keep_both_btn);
    btn_row.append(&replace_btn);
    body.append(&btn_row);

    let cb_slot = Rc::new(RefCell::new(Some(on_choice)));
    let choose = {
        let cb_slot = Rc::clone(&cb_slot);
        let apply_all_chk = apply_all_chk;
        let win_weak = win.downgrade();
        move |resolution: ConflictResolution| {
            let apply_all = apply_all_chk.is_active();
            if let Some(cb) = cb_slot.borrow_mut().take() {
                cb(resolution, apply_all);
            }
            if let Some(w) = win_weak.upgrade() {
                w.close();
            }
        }
    };

    let c_skip = choose.clone();
    skip_btn.connect_clicked(move |_| c_skip(ConflictResolution::Skip));
    let c_both = choose.clone();
    keep_both_btn.connect_clicked(move |_| c_both(ConflictResolution::KeepBoth));
    let c_replace = choose;
    replace_btn.connect_clicked(move |_| c_replace(ConflictResolution::Replace));

    let cb_close = Rc::clone(&cb_slot);
    win.connect_close_request(move |_| {
        if let Some(cb) = cb_close.borrow_mut().take() {
            cb(ConflictResolution::Skip, false);
        }
        glib::Propagation::Proceed
    });

    win.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_stem_selection_handles_files_dotfiles_unicode_and_dirs() {
        assert_eq!(rename_stem_char_len("report.pdf", false), 6);
        assert_eq!(rename_stem_char_len("日本語.txt", false), 3);
        assert_eq!(rename_stem_char_len(".gitignore", false), 10);
        assert_eq!(rename_stem_char_len("my.folder", true), 9);
        assert_eq!(rename_stem_char_len("README", false), 6);
    }

    #[test]
    fn name_and_server_validation_work() {
        assert_eq!(validate_entry_name("  Docs ").unwrap(), "Docs");
        assert!(validate_entry_name("").is_err());
        assert!(validate_entry_name("   ").is_err());
        assert!(validate_entry_name(".").is_err());
        assert!(validate_entry_name("..").is_err());
        assert!(validate_entry_name("a/b").is_err());

        assert_eq!(
            validate_server_url("smb://nas.local/media").unwrap(),
            "smb://nas.local/media"
        );
        assert!(validate_server_url("http://example.com").is_err());
        assert!(validate_server_url("sftp://").is_err());
    }

    #[test]
    fn archive_extension_swapping_and_tilde_expansion() {
        assert_eq!(archive_name_with_ext("photos", ".zip"), "photos.zip");
        assert_eq!(archive_name_with_ext("photos.zip", ".tar.gz"), "photos.tar.gz");
        assert_eq!(
            archive_name_with_ext("photos.tar.gz", ".tar.xz"),
            "photos.tar.xz"
        );
        assert_eq!(
            archive_name_with_ext("photos.tar.xz", ".tar.zst"),
            "photos.tar.zst"
        );
        assert_eq!(archive_name_with_ext("photos.tar.zst", ".7z"), "photos.7z");
        assert_eq!(archive_name_with_ext("photos.7Z", ".zip"), "photos.zip");
        assert!(has_compress_extension("bundle.TAR.ZST"));
        assert!(has_compress_extension("bundle.7z"));
        assert!(!has_compress_extension("notes.txt"));

        let home = user_dirs().home;
        assert_eq!(expand_tilde_and_resolve("~", Path::new("/tmp")), home);
        assert_eq!(
            expand_tilde_and_resolve("~/Downloads", Path::new("/tmp")),
            home.join("Downloads")
        );
        assert_eq!(
            expand_tilde_and_resolve("sub/dir", Path::new("/var")),
            PathBuf::from("/var/sub/dir")
        );
    }

    #[test]
    fn tab_completion_completes_matching_subdirs() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("Projects")).unwrap();
        std::fs::create_dir_all(tmp.path().join("Pictures")).unwrap();

        let (completed, matches) =
            complete_directory_prefix(&format!("{}/Proj", tmp.path().display()), tmp.path());
        assert_eq!(matches, vec!["Projects".to_string()]);
        assert_eq!(
            completed.as_deref(),
            Some(format!("{}/Projects/", tmp.path().display()).as_str())
        );

        let (lcp, multi) =
            complete_directory_prefix(&format!("{}/P", tmp.path().display()), tmp.path());
        assert_eq!(multi.len(), 2);
        assert_eq!(
            lcp.as_deref(),
            Some(format!("{}/P", tmp.path().display()).as_str())
        );
    }
}
