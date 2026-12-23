//! AirDrop staging shelf (`~/.local/share/notchnux/shelf`), clipboard integration,
//! and XDG Desktop Portal FileChooser support.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gio::prelude::*;

use crate::i18n::tr;

#[derive(Debug, Clone)]
pub struct ShelfFile {
    pub name: String,
    pub path: PathBuf,
    pub uri: String,
    pub size_str: String,
    pub icon_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteKind {
    File,
    Image,
    Text,
}

#[derive(Debug, Clone)]
pub struct ShelfHelper {
    shelf_dir: PathBuf,
    notes_file: PathBuf,
}

impl ShelfHelper {
    pub fn new() -> Self {
        let base = glib::user_data_dir().join("notchnux");
        Self::with_dir(base)
    }

    pub fn with_dir(base: PathBuf) -> Self {
        let shelf_dir = base.join("shelf");
        let notes_file = base.join("notes.txt");
        let helper = Self {
            shelf_dir,
            notes_file,
        };
        helper.ensure_directories();
        helper
    }

    pub fn shelf_dir(&self) -> &Path {
        &self.shelf_dir
    }

    fn ensure_directories(&self) {
        if let Err(err) = fs::create_dir_all(&self.shelf_dir) {
            eprintln!("NotchNux: Error creating shelf dir: {err}");
        } else {
            let _ = fs::set_permissions(&self.shelf_dir, fs::Permissions::from_mode(0o700));
        }
        if !self.notes_file.exists() {
            let _ = fs::write(&self.notes_file, b"");
        }
    }

    pub fn get_files(&self) -> Vec<ShelfFile> {
        let mut list = Vec::new();
        let dir = gio::File::for_path(&self.shelf_dir);
        let Ok(enumerator) = dir.enumerate_children(
            "standard::name,standard::size,standard::icon,standard::type",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        ) else {
            return list;
        };

        while let Ok(Some(info)) = enumerator.next_file(gio::Cancellable::NONE) {
            if info.file_type() != gio::FileType::Regular {
                continue;
            }
            let name = info.name().to_string_lossy().into_owned();
            let size = info.size().max(0) as u64;
            let child = dir.child(&name);
            let path = self.shelf_dir.join(&name);
            let uri = child.uri().to_string();

            let mut icon_name = "text-x-generic-symbolic".to_string();
            if let Some(gicon) = info.icon() {
                if let Some(icon_str) = gicon.to_string() {
                    let parts: Vec<&str> = icon_str.split(' ').collect();
                    if let Some(sym) = parts.iter().find(|n| n.ends_with("-symbolic")) {
                        icon_name = (*sym).to_string();
                    } else if let Some(first) = parts.first().filter(|s| !s.is_empty()) {
                        icon_name = (*first).to_string();
                    }
                }
            }

            list.push(ShelfFile {
                name,
                path,
                uri,
                size_str: format_size(size),
                icon_name,
            });
        }
        list
    }

    pub fn add_file(&self, src_uri_or_path: &str) -> bool {
        self.ensure_directories();
        let src = gio::File::for_commandline_arg(src_uri_or_path);
        if !src.is_native()
            || src.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
                != gio::FileType::Regular
        {
            return false;
        }
        let shelf = gio::File::for_path(&self.shelf_dir);
        if src.parent().is_some_and(|p| p.equal(&shelf)) {
            return false;
        }
        let Some(base) = src.basename() else {
            return false;
        };
        let base_str = base.to_string_lossy().into_owned();
        let (stem, ext) = match base_str.rfind('.') {
            Some(dot) if dot > 0 => (&base_str[..dot], &base_str[dot..]),
            _ => (base_str.as_str(), ""),
        };

        let mut candidate = base_str.clone();
        let mut copy_num = 2u32;
        loop {
            let dest = shelf.child(&candidate);
            match src.copy(
                &dest,
                gio::FileCopyFlags::NONE,
                gio::Cancellable::NONE,
                None,
            ) {
                Ok(_) => return true,
                Err(err) => {
                    if err.matches(gio::IOErrorEnum::Exists) {
                        candidate = format!("{stem} ({copy_num}){ext}");
                        copy_num += 1;
                    } else {
                        eprintln!(
                            "NotchNux: Failed to add file {src_uri_or_path} to shelf: {err}"
                        );
                        return false;
                    }
                }
            }
        }
    }

    pub fn add_text_snippet(&self, text: &str) -> bool {
        self.ensure_directories();
        let clean = text.trim();
        if clean.is_empty() {
            return false;
        }
        let mut preview: String = clean
            .chars()
            .take(24)
            .map(|c| match c {
                '\r' | '\n' | '\t' | '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
                _ => c,
            })
            .collect();
        preview = preview.trim().to_string();
        if preview.is_empty() {
            preview = tr("Snippet");
        }
        let dest = self.shelf_dir.join(format!("{preview}.txt"));
        match fs::write(&dest, clean.as_bytes()) {
            Ok(_) => true,
            Err(err) => {
                eprintln!("NotchNux: Failed to add text snippet: {err}");
                false
            }
        }
    }

    pub fn delete_file(&self, path: &Path) -> bool {
        if path.exists() {
            fs::remove_file(path).is_ok()
        } else {
            false
        }
    }

    pub fn clear_shelf(&self) {
        let Ok(entries) = fs::read_dir(&self.shelf_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }

    pub fn open_file(&self, path: &Path) {
        let uri = gio::File::for_path(path).uri();
        if let Err(err) = gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE) {
            eprintln!("NotchNux: Failed to open file {}: {err}", path.display());
        }
    }

    pub fn show_in_files(&self, path: &Path) {
        let arg = path.as_os_str();
        let _ = gio::Subprocess::newv(
            &[std::ffi::OsStr::new("files-rs"), std::ffi::OsStr::new("--select"), arg],
            gio::SubprocessFlags::NONE,
        );
    }

    pub fn open_downloads_folder(&self) {
        let downloads = glib::user_special_dir(glib::UserDirectory::Downloads)
            .unwrap_or_else(|| glib::home_dir().join("Downloads"));
        self.open_file(&downloads);
    }

    pub fn copy_file_to_clipboard(&self, path: &Path) -> bool {
        if !path.exists() {
            return false;
        }
        let Some(wl_copy) = resolve_wl_tool(option_env!("WL_COPY_BIN"), "wl-copy") else {
            return false;
        };
        let uri = gio::File::for_path(path).uri();
        let payload = format!("{uri}\r\n");
        let argv = [
            wl_copy.as_os_str(),
            std::ffi::OsStr::new("--type"),
            std::ffi::OsStr::new("text/uri-list"),
            std::ffi::OsStr::new(&payload),
        ];
        gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE).is_ok()
    }

    pub fn paste_from_clipboard_or_dnd<F>(&self, cb: F)
    where
        F: FnOnce(i32, Option<PasteKind>) + 'static,
    {
        let Some(wl_paste) = resolve_wl_tool(option_env!("WL_PASTE_BIN"), "wl-paste") else {
            cb(-1, None);
            return;
        };
        let shelf = self.clone();
        try_paste_uri_list(shelf.clone(), wl_paste.clone(), true, move |n| {
            if n > 0 {
                cb(n, Some(PasteKind::File));
                return;
            }
            let s2 = shelf.clone();
            let wp2 = wl_paste.clone();
            try_paste_uri_list(s2.clone(), wp2.clone(), false, move |n2| {
                if n2 > 0 {
                    cb(n2, Some(PasteKind::File));
                    return;
                }
                let s3 = s2.clone();
                let wp3 = wp2.clone();
                try_paste_image(s3.clone(), wp3.clone(), move |ok| {
                    if ok {
                        cb(1, Some(PasteKind::Image));
                        return;
                    }
                    try_paste_text(s3, wp3, cb);
                });
            });
        });
    }

    pub fn pick_files_into_shelf<F>(&self, cb: F)
    where
        F: FnOnce(usize) + 'static,
    {
        let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
            cb(0);
            return;
        };
        let token = format!("notchnux_{}", rand::random::<u32>() & 0x7fff_ffff);
        let sender = bus
            .unique_name()
            .map(|n| n.trim_start_matches(':').replace('.', "_"))
            .unwrap_or_default();
        let request_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

        let sub_slot = std::rc::Rc::new(std::cell::RefCell::new(None::<gio::SignalSubscriptionId>));
        let cb_slot = std::rc::Rc::new(std::cell::RefCell::new(Some(cb)));
        let bus_finish = bus.clone();
        let sub_slot_finish = sub_slot.clone();
        let cb_slot_finish = cb_slot.clone();
        let finish = std::rc::Rc::new(move |added: usize| {
            if let Some(id) = sub_slot_finish.borrow_mut().take() {
                bus_finish.signal_unsubscribe(id);
            }
            if let Some(f) = cb_slot_finish.borrow_mut().take() {
                f(added);
            }
        });

        let shelf = self.clone();
        let finish_sig = finish.clone();
        let sub = bus.signal_subscribe(
            Some("org.freedesktop.portal.Desktop"),
            Some("org.freedesktop.portal.Request"),
            Some("Response"),
            Some(&request_path),
            None,
            gio::DBusSignalFlags::NONE,
            move |_conn, _sender, _path, _iface, _signal, params| {
                let mut added = 0usize;
                if let Some((code, results)) = params
                    .get::<(u32, std::collections::HashMap<String, glib::Variant>)>()
                {
                    if code == 0 {
                        if let Some(uris_v) = results.get("uris") {
                            if let Some(uris) = uris_v.get::<Vec<String>>() {
                                for uri in uris {
                                    if shelf.add_file(&uri) {
                                        added += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                finish_sig(added);
            },
        );
        *sub_slot.borrow_mut() = Some(sub);

        let mut opts = std::collections::HashMap::<&str, glib::Variant>::new();
        opts.insert("handle_token", glib::Variant::from(token.as_str()));
        opts.insert("multiple", glib::Variant::from(true));

        let title = tr("Add to shelf");
        let params = glib::Variant::from(("", title.as_str(), opts));
        let finish_call = finish.clone();
        bus.call(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.FileChooser",
            "OpenFile",
            Some(&params),
            Some(glib::VariantTy::new("(o)").unwrap()),
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            move |res| {
                if let Err(err) = res {
                    eprintln!("NotchNux: FileChooser portal call failed: {err}");
                    finish_call(0);
                }
            },
        );
    }

    pub fn save_copy_to_chosen_path<F>(&self, file_path: &Path, cb: F)
    where
        F: FnOnce(usize) + 'static,
    {
        let src = gio::File::for_path(file_path);
        if !src.query_exists(gio::Cancellable::NONE) {
            cb(0);
            return;
        }
        let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
            cb(0);
            return;
        };
        let token = format!("notchnux_{}", rand::random::<u32>() & 0x7fff_ffff);
        let sender = bus
            .unique_name()
            .map(|n| n.trim_start_matches(':').replace('.', "_"))
            .unwrap_or_default();
        let request_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

        let sub_slot = std::rc::Rc::new(std::cell::RefCell::new(None::<gio::SignalSubscriptionId>));
        let cb_slot = std::rc::Rc::new(std::cell::RefCell::new(Some(cb)));
        let bus_finish = bus.clone();
        let sub_slot_finish = sub_slot.clone();
        let cb_slot_finish = cb_slot.clone();
        let finish = std::rc::Rc::new(move |n: usize| {
            if let Some(id) = sub_slot_finish.borrow_mut().take() {
                bus_finish.signal_unsubscribe(id);
            }
            if let Some(f) = cb_slot_finish.borrow_mut().take() {
                f(n);
            }
        });

        let src_copy = src.clone();
        let finish_sig = finish.clone();
        let sub = bus.signal_subscribe(
            Some("org.freedesktop.portal.Desktop"),
            Some("org.freedesktop.portal.Request"),
            Some("Response"),
            Some(&request_path),
            None,
            gio::DBusSignalFlags::NONE,
            move |_conn, _sender, _path, _iface, _signal, params| {
                let mut copied = 0usize;
                if let Some((code, results)) = params
                    .get::<(u32, std::collections::HashMap<String, glib::Variant>)>()
                {
                    if code == 0 {
                        if let Some(uris_v) = results.get("uris") {
                            if let Some(uris) = uris_v.get::<Vec<String>>() {
                                if let Some(first) = uris.first() {
                                    let dest = gio::File::for_uri(first);
                                    if src_copy
                                        .copy(
                                            &dest,
                                            gio::FileCopyFlags::OVERWRITE,
                                            gio::Cancellable::NONE,
                                            None,
                                        )
                                        .is_ok()
                                    {
                                        copied = 1;
                                    }
                                }
                            }
                        }
                    }
                }
                finish_sig(copied);
            },
        );
        *sub_slot.borrow_mut() = Some(sub);

        let current_name = src
            .basename()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder_uri = src
            .parent()
            .map(|p| p.uri().to_string())
            .unwrap_or_default();
        let mut folder_bytes = folder_uri.into_bytes();
        folder_bytes.push(0);

        let mut opts = std::collections::HashMap::<&str, glib::Variant>::new();
        opts.insert("handle_token", glib::Variant::from(token.as_str()));
        opts.insert("current_name", glib::Variant::from(current_name.as_str()));
        opts.insert(
            "current_folder",
            glib::Variant::from(folder_bytes.as_slice()),
        );
        opts.insert("modal", glib::Variant::from(true));

        let title = tr("Save a copy");
        let params = glib::Variant::from(("", title.as_str(), opts));
        let finish_call = finish.clone();
        bus.call(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.FileChooser",
            "SaveFile",
            Some(&params),
            Some(glib::VariantTy::new("(o)").unwrap()),
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            move |res| {
                if let Err(err) = res {
                    eprintln!("NotchNux: FileChooser SaveFile failed: {err}");
                    finish_call(0);
                }
            },
        );
    }

    pub fn load_notes(&self) -> String {
        fs::read_to_string(&self.notes_file).unwrap_or_default()
    }

    pub fn save_notes(&self, text: &str) {
        let _ = fs::write(&self.notes_file, text.as_bytes());
    }
}

impl Default for ShelfHelper {
    fn default() -> Self {
        Self::new()
    }
}

fn resolve_wl_tool(compiled: Option<&str>, name: &str) -> Option<PathBuf> {
    if let Some(p) = compiled {
        if !p.is_empty() && !p.starts_with('@') {
            let path = Path::new(p);
            if path.is_file() {
                return Some(path.to_path_buf());
            }
        }
    }
    glib::find_program_in_path(name)
}

fn try_paste_uri_list<F: FnOnce(i32) + 'static>(
    shelf: ShelfHelper,
    wl_paste: PathBuf,
    primary: bool,
    cb: F,
) {
    let mut args: Vec<&std::ffi::OsStr> = vec![wl_paste.as_os_str()];
    if primary {
        args.push(std::ffi::OsStr::new("--primary"));
    }
    args.push(std::ffi::OsStr::new("--no-newline"));
    args.push(std::ffi::OsStr::new("--type"));
    args.push(std::ffi::OsStr::new("text/uri-list"));

    let Ok(proc) = gio::Subprocess::newv(
        &args,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    ) else {
        cb(0);
        return;
    };
    proc.communicate_utf8_async(None, gio::Cancellable::NONE, move |res| {
        let mut added = 0;
        if let Ok((Some(stdout), _)) = res {
            for line in stdout.lines() {
                let l = line.trim();
                if !l.is_empty() && !l.starts_with('#') && shelf.add_file(l) {
                    added += 1;
                }
            }
        }
        cb(added);
    });
}

fn try_paste_image<F: FnOnce(bool) + 'static>(shelf: ShelfHelper, wl_paste: PathBuf, cb: F) {
    let args = [
        wl_paste.as_os_str(),
        std::ffi::OsStr::new("--no-newline"),
        std::ffi::OsStr::new("--type"),
        std::ffi::OsStr::new("image/png"),
    ];
    let Ok(proc) = gio::Subprocess::newv(
        &args,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    ) else {
        cb(false);
        return;
    };
    proc.communicate_async(None, gio::Cancellable::NONE, move |res| {
        if let Ok((Some(bytes), _)) = res {
            if bytes.len() > 64 {
                let secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let dt = glib::DateTime::from_unix_local(secs as i64)
                    .and_then(|d| d.format("%Y-%m-%dT%H-%M-%S"))
                    .map(|s| s.to_string())
                    .unwrap_or_else(|_| format!("{secs}"));
                let dest = shelf.shelf_dir().join(format!("Image_{dt}.png"));
                if fs::write(&dest, bytes.as_ref()).is_ok() {
                    cb(true);
                    return;
                }
            }
        }
        cb(false);
    });
}

fn try_paste_text<F: FnOnce(i32, Option<PasteKind>) + 'static>(
    shelf: ShelfHelper,
    wl_paste: PathBuf,
    cb: F,
) {
    let args = [wl_paste.as_os_str(), std::ffi::OsStr::new("--no-newline")];
    let Ok(proc) = gio::Subprocess::newv(
        &args,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    ) else {
        cb(0, None);
        return;
    };
    proc.communicate_utf8_async(None, gio::Cancellable::NONE, move |res| {
        if let Ok((Some(stdout), _)) = res {
            let text = stdout.trim();
            if !text.is_empty() {
                let mut added = 0;
                for line in text.lines() {
                    let l = line.trim();
                    if l.starts_with("file://") && shelf.add_file(l) {
                        added += 1;
                    }
                }
                if added > 0 {
                    cb(added, Some(PasteKind::File));
                    return;
                }
                if shelf.add_text_snippet(text) {
                    cb(1, Some(PasteKind::Text));
                    return;
                }
            }
        }
        cb(0, None);
    });
}

pub fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const SIZES: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx + 1 < SIZES.len() {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        let rounded = (val * 10.0).round() / 10.0;
        if (rounded.fract()).abs() < 1e-6 {
            format!("{} {}", rounded as u64, SIZES[idx])
        } else {
            format!("{rounded:.1} {}", SIZES[idx])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn shelf_add_deduplicate_list_and_clear() {
        let td = tempdir().unwrap();
        let base = td.path().join("data");
        let shelf = ShelfHelper::with_dir(base);

        let src_dir = td.path().join("src");
        fs::create_dir_all(&src_dir).unwrap();
        let src_file = src_dir.join("note.txt");
        fs::write(&src_file, b"hello shelf").unwrap();

        assert!(shelf.add_file(src_file.to_str().unwrap()));
        assert!(shelf.add_file(src_file.to_str().unwrap()));

        let files = shelf.get_files();
        assert_eq!(files.len(), 2);
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"note.txt"));
        assert!(names.contains(&"note (2).txt"));

        assert!(shelf.add_text_snippet("Line 1\nLine 2"));
        assert_eq!(shelf.get_files().len(), 3);

        shelf.clear_shelf();
        assert!(shelf.get_files().is_empty());
    }

    #[test]
    fn size_formatting_matches_original() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2048), "2 KB");
    }
}
