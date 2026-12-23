//! XDG Desktop Portal `org.freedesktop.impl.portal.FileChooser` backend.
//!
//! Runs as a pure GLib/GIO D-Bus service (`files-rs --file-chooser-portal`) and
//! spawns `files-rs` in picker mode (`--choose-file`, `--choose-files`,
//! `--choose-folder`, `--choose-folders`, `--save-file`) on demand.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use gio::prelude::*;
use glib::variant::FromVariant;

use finder_model::{path_to_file_uri, write_file_atomic, xdg_state_home};

const PORTAL_BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.files_rs";
const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
const FILE_CHOOSER_IFACE: &str = "org.freedesktop.impl.portal.FileChooser";
const REQUEST_IFACE: &str = "org.freedesktop.impl.portal.Request";

const RESPONSE_SUCCESS: u32 = 0;
const RESPONSE_USER_CANCELLED: u32 = 1;
const RESPONSE_OTHER: u32 = 2;

const FILE_CHOOSER_XML: &str = r#"
<node>
  <interface name="org.freedesktop.impl.portal.FileChooser">
    <method name="OpenFile">
      <arg type="o" name="handle" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/>
      <arg type="s" name="title" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/>
      <arg type="a{sv}" name="results" direction="out"/>
    </method>
    <method name="SaveFile">
      <arg type="o" name="handle" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/>
      <arg type="s" name="title" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/>
      <arg type="a{sv}" name="results" direction="out"/>
    </method>
    <method name="SaveFiles">
      <arg type="o" name="handle" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="parent_window" direction="in"/>
      <arg type="s" name="title" direction="in"/>
      <arg type="a{sv}" name="options" direction="in"/>
      <arg type="u" name="response" direction="out"/>
      <arg type="a{sv}" name="results" direction="out"/>
    </method>
  </interface>
</node>
"#;

const REQUEST_XML: &str = r#"
<node>
  <interface name="org.freedesktop.impl.portal.Request">
    <method name="Close"/>
  </interface>
</node>
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalMethod {
    OpenFile,
    SaveFile,
    SaveFiles,
}

impl PortalMethod {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "OpenFile" => Some(Self::OpenFile),
            "SaveFile" => Some(Self::SaveFile),
            "SaveFiles" => Some(Self::SaveFiles),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedPortalRequest {
    pub method: PortalMethod,
    pub handle: String,
    pub app_id: String,
    pub title: String,
    pub accept_label: Option<String>,
    pub multiple: bool,
    pub directory: bool,
    pub initial_directory: Option<PathBuf>,
    pub initial_filename: Option<String>,
    pub save_files: Vec<String>,
    pub choices: Vec<(String, String)>,
    pub current_filter: Option<glib::Variant>,
}

/// Decodes a NUL-terminated D-Bus `ay` C-string byte slice into a `PathBuf`.
pub fn decode_c_path_bytes(bytes: &[u8]) -> Option<PathBuf> {
    let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(&[]);
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(trimmed.to_vec())))
}

/// Decodes a NUL-terminated D-Bus `ay` filename byte slice into a basename string.
pub fn decode_c_filename_bytes(bytes: &[u8]) -> Option<String> {
    let path = decode_c_path_bytes(bytes)?;
    let name = path.file_name()?.to_string_lossy().trim().to_string();
    if name.is_empty() || name == "." || name == ".." {
        None
    } else {
        Some(name)
    }
}

/// Strips GTK mnemonic underscores (`__` -> `_`, single `_` removed).
pub fn strip_mnemonic_underscores(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                out.push('_');
                let _ = chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Generates a non-colliding path in `dir` for `name` (e.g. `foo (2).txt`).
pub fn unique_save_path(dir: &Path, name: &str) -> PathBuf {
    let safe_name = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .unwrap_or("file");

    let candidate = dir.join(safe_name);
    if fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }

    let p = Path::new(safe_name);
    let (stem, ext) = match (
        p.file_stem().and_then(|s| s.to_str()),
        p.extension().and_then(|e| e.to_str()),
    ) {
        (Some(s), Some(e)) if !s.is_empty() => (s, Some(e)),
        _ => (safe_name, None),
    };

    for idx in 2u32..10_000 {
        let next_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let next_path = dir.join(&next_name);
        if fs::symlink_metadata(&next_path).is_err() {
            return next_path;
        }
    }

    dir.join(format!("{safe_name}.new"))
}

fn last_folders_store_path() -> PathBuf {
    xdg_state_home().join("files-rs/portal-last-folders.json")
}

fn legacy_last_folders_store_path() -> PathBuf {
    xdg_state_home().join("finder-rs/portal-last-folders.json")
}

fn ensure_last_folders_store_path() -> PathBuf {
    let path = last_folders_store_path();
    let legacy = legacy_last_folders_store_path();
    if !path.exists() && legacy.exists() {
        if let Ok(raw) = fs::read(&legacy) {
            let _ = write_file_atomic(&path, &raw);
        }
    }
    path
}

pub(crate) fn load_last_folder_from(store_path: &Path, app_id: &str) -> Option<PathBuf> {
    if app_id.trim().is_empty() {
        return None;
    }
    let raw = fs::read_to_string(store_path).ok()?;
    let map: HashMap<String, String> = serde_json::from_str(&raw).ok()?;
    let candidate = PathBuf::from(map.get(app_id)?);
    if candidate.is_dir() {
        Some(candidate)
    } else {
        None
    }
}

pub(crate) fn save_last_folder_to(store_path: &Path, app_id: &str, folder: &Path) {
    if app_id.trim().is_empty() || !folder.is_dir() {
        return;
    }
    let mut map: HashMap<String, String> = fs::read_to_string(store_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    map.insert(app_id.to_string(), folder.to_string_lossy().into_owned());
    if let Ok(json) = serde_json::to_vec_pretty(&map) {
        let _ = write_file_atomic(store_path, &json);
    }
}

fn folder_to_remember(method: PortalMethod, paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    if matches!(method, PortalMethod::SaveFiles) || first.is_dir() {
        if first.is_dir() {
            return Some(first.clone());
        }
    }
    first.parent().filter(|p| p.is_dir()).map(Path::to_path_buf)
}

fn extract_choices(dict: &glib::VariantDict) -> Vec<(String, String)> {
    let Some(val) = dict.lookup_value("choices", None) else {
        return Vec::new();
    };
    let Some(items) = Vec::<(String, String, Vec<(String, String)>, String)>::from_variant(&val)
    else {
        return Vec::new();
    };
    items
        .into_iter()
        .map(|(choice_id, _label, options, selected)| {
            let resolved = if !selected.is_empty() {
                selected
            } else if options.is_empty() {
                "false".to_string()
            } else {
                options[0].0.clone()
            };
            (choice_id, resolved)
        })
        .collect()
}

fn parse_request_with_store(
    method: PortalMethod,
    params: &glib::Variant,
    last_folders_path: &Path,
) -> Result<ParsedPortalRequest, String> {
    let handle = params
        .child_value(0)
        .get::<String>()
        .ok_or_else(|| "missing handle".to_string())?;
    let app_id = params.child_value(1).get::<String>().unwrap_or_default();
    let title = params.child_value(3).get::<String>().unwrap_or_default();
    let options_var = params.child_value(4);
    let dict = glib::VariantDict::new(Some(&options_var));

    let multiple = dict.lookup::<bool>("multiple").ok().flatten().unwrap_or(false);
    let directory = dict
        .lookup::<bool>("directory")
        .ok()
        .flatten()
        .unwrap_or(false);
    let accept_label = dict
        .lookup::<String>("accept_label")
        .ok()
        .flatten()
        .map(|s| strip_mnemonic_underscores(&s))
        .filter(|s| !s.is_empty());

    let mut initial_directory: Option<PathBuf> = None;
    let mut initial_filename: Option<String> = None;

    if method == PortalMethod::SaveFile {
        if let Some(val) = dict.lookup_value("current_file", None) {
            if let Some(bytes) = Vec::<u8>::from_variant(&val) {
                if let Some(file_path) = decode_c_path_bytes(&bytes) {
                    if let Some(name) = file_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|s| !s.is_empty())
                    {
                        initial_filename = Some(name);
                    }
                    if let Some(parent) = file_path.parent().filter(|p| p.is_dir()) {
                        initial_directory = Some(parent.to_path_buf());
                    }
                }
            }
        }
        if initial_filename.is_none() {
            initial_filename = dict
                .lookup::<String>("current_name")
                .ok()
                .flatten()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }

    if initial_directory.is_none() {
        if let Some(val) = dict.lookup_value("current_folder", None) {
            if let Some(bytes) = Vec::<u8>::from_variant(&val) {
                if let Some(dir) = decode_c_path_bytes(&bytes).filter(|p| p.is_dir()) {
                    initial_directory = Some(dir);
                }
            }
        }
    }

    if initial_directory.is_none() {
        initial_directory = load_last_folder_from(last_folders_path, &app_id);
    }

    let save_files = if method == PortalMethod::SaveFiles {
        dict.lookup_value("files", None)
            .and_then(|v| Vec::<Vec<u8>>::from_variant(&v))
            .map(|list| {
                list.into_iter()
                    .filter_map(|b| decode_c_filename_bytes(&b))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let choices = extract_choices(&dict);
    let current_filter = dict.lookup_value("current_filter", None);

    Ok(ParsedPortalRequest {
        method,
        handle,
        app_id,
        title,
        accept_label,
        multiple,
        directory,
        initial_directory,
        initial_filename,
        save_files,
        choices,
        current_filter,
    })
}

/// Builds CLI arguments (excluding argv[0]) for launching `files-rs` in picker mode.
pub fn build_picker_args(req: &ParsedPortalRequest) -> Vec<OsString> {
    let mut args = Vec::new();
    match req.method {
        PortalMethod::OpenFile => {
            if req.directory && req.multiple {
                args.push(OsString::from("--choose-folders"));
            } else if req.directory {
                args.push(OsString::from("--choose-folder"));
            } else if req.multiple {
                args.push(OsString::from("--choose-files"));
            } else {
                args.push(OsString::from("--choose-file"));
            }
        }
        PortalMethod::SaveFile => {
            args.push(OsString::from("--save-file"));
            if let Some(ref name) = req.initial_filename {
                args.push(OsString::from("--filename"));
                args.push(OsString::from(name));
            }
        }
        PortalMethod::SaveFiles => {
            args.push(OsString::from("--choose-folder"));
        }
    }

    let title = req.title.trim();
    if !title.is_empty() {
        args.push(OsString::from("--title"));
        args.push(OsString::from(title));
    }

    if let Some(ref accept) = req.accept_label {
        if !accept.trim().is_empty() {
            args.push(OsString::from("--accept-label"));
            args.push(OsString::from(accept.trim()));
        }
    }

    if let Some(ref dir) = req.initial_directory {
        if dir.is_dir() {
            args.push(OsString::from("--directory"));
            args.push(dir.as_os_str().to_os_string());
        }
    }

    args
}

fn resolve_picker_binary() -> Result<PathBuf, String> {
    if let Some(override_bin) = std::env::var_os("FILES_RS_PORTAL_PICKER_BIN").filter(|s| !s.is_empty())
    {
        return Ok(PathBuf::from(override_bin));
    }
    std::env::current_exe().map_err(|e| format!("failed to resolve files-rs binary: {e}"))
}

fn build_portal_reply(
    response: u32,
    uris: Vec<String>,
    choices: Vec<(String, String)>,
    writable: Option<bool>,
    current_filter: Option<glib::Variant>,
) -> glib::Variant {
    let mut results: HashMap<&'static str, glib::Variant> = HashMap::new();
    if response == RESPONSE_SUCCESS {
        results.insert("uris", uris.to_variant());
        results.insert("choices", choices.to_variant());
        if let Some(w) = writable {
            results.insert("writable", w.to_variant());
        }
        if let Some(filter) = current_filter {
            results.insert("current_filter", filter);
        }
    }
    (response, results).to_variant()
}

fn parse_picker_stdout(stdout: &str) -> Vec<PathBuf> {
    stdout
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn handle_file_chooser_call(
    connection: &gio::DBusConnection,
    request_iface: &gio::DBusInterfaceInfo,
    method: PortalMethod,
    params: &glib::Variant,
    invocation: gio::DBusMethodInvocation,
) {
    let store_path = ensure_last_folders_store_path();
    let req = match parse_request_with_store(method, params, &store_path) {
        Ok(req) => req,
        Err(err) => {
            invocation.return_error(gio::DBusError::InvalidArgs, &err);
            return;
        }
    };

    let picker_bin = match resolve_picker_binary() {
        Ok(bin) => bin,
        Err(err) => {
            eprintln!("files-rs portal: {err}");
            let reply = build_portal_reply(RESPONSE_OTHER, Vec::new(), Vec::new(), None, None);
            invocation.return_value(Some(&reply));
            return;
        }
    };

    let picker_args = build_picker_args(&req);
    let mut argv: Vec<&OsStr> = Vec::with_capacity(1 + picker_args.len());
    argv.push(picker_bin.as_os_str());
    for arg in &picker_args {
        argv.push(arg.as_os_str());
    }

    let subprocess = match gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE) {
        Ok(proc) => proc,
        Err(err) => {
            eprintln!("files-rs portal: failed to spawn picker: {err}");
            let reply = build_portal_reply(RESPONSE_OTHER, Vec::new(), Vec::new(), None, None);
            invocation.return_value(Some(&reply));
            return;
        }
    };

    let invocation_slot: Rc<RefCell<Option<gio::DBusMethodInvocation>>> =
        Rc::new(RefCell::new(Some(invocation)));
    let reg_slot: Rc<RefCell<Option<gio::RegistrationId>>> = Rc::new(RefCell::new(None));

    if glib::Variant::is_object_path(&req.handle) {
        let inv_for_close = Rc::clone(&invocation_slot);
        let reg_for_close = Rc::clone(&reg_slot);
        let conn_for_close = connection.clone();
        let proc_for_close = subprocess.clone();
        if let Ok(reg_id) = connection
            .register_object(&req.handle, request_iface)
            .method_call(move |_, _, _, _, req_method, _, req_invocation| {
                if req_method == "Close" {
                    proc_for_close.force_exit();
                    if let Some(id) = reg_for_close.borrow_mut().take() {
                        let _ = conn_for_close.unregister_object(id);
                    }
                    if let Some(inv) = inv_for_close.borrow_mut().take() {
                        let reply =
                            build_portal_reply(RESPONSE_OTHER, Vec::new(), Vec::new(), None, None);
                        inv.return_value(Some(&reply));
                    }
                    req_invocation.return_value(None);
                } else {
                    req_invocation.return_error(
                        gio::DBusError::UnknownMethod,
                        "Unknown method on Request",
                    );
                }
            })
            .build()
        {
            *reg_slot.borrow_mut() = Some(reg_id);
        }
    }

    let conn_cleanup = connection.clone();
    let proc_check = subprocess.clone();
    subprocess.communicate_utf8_async(None, gio::Cancellable::NONE, move |res| {
        if let Some(reg_id) = reg_slot.borrow_mut().take() {
            let _ = conn_cleanup.unregister_object(reg_id);
        }

        let Some(inv) = invocation_slot.borrow_mut().take() else {
            return;
        };

        let Ok((stdout_opt, _)) = res else {
            let reply =
                build_portal_reply(RESPONSE_USER_CANCELLED, Vec::new(), Vec::new(), None, None);
            inv.return_value(Some(&reply));
            return;
        };

        if !proc_check.is_successful() {
            let reply =
                build_portal_reply(RESPONSE_USER_CANCELLED, Vec::new(), Vec::new(), None, None);
            inv.return_value(Some(&reply));
            return;
        }

        let stdout = stdout_opt.as_deref().unwrap_or("");
        let picked = parse_picker_stdout(stdout);
        if picked.is_empty() {
            let reply =
                build_portal_reply(RESPONSE_USER_CANCELLED, Vec::new(), Vec::new(), None, None);
            inv.return_value(Some(&reply));
            return;
        }

        let final_paths: Vec<PathBuf> = if req.method == PortalMethod::SaveFiles {
            let target_dir = &picked[0];
            if req.save_files.is_empty() {
                vec![target_dir.clone()]
            } else {
                req.save_files
                    .iter()
                    .map(|name| unique_save_path(target_dir, name))
                    .collect()
            }
        } else {
            picked
        };

        if let Some(folder) = folder_to_remember(req.method, &final_paths) {
            save_last_folder_to(&store_path, &req.app_id, &folder);
        }

        let uris: Vec<String> = final_paths.iter().map(|p| path_to_file_uri(p)).collect();
        let writable = (req.method == PortalMethod::OpenFile).then_some(true);
        let reply = build_portal_reply(
            RESPONSE_SUCCESS,
            uris,
            req.choices,
            writable,
            req.current_filter,
        );
        inv.return_value(Some(&reply));
    });
}

/// Runs the `org.freedesktop.impl.portal.desktop.files_rs` D-Bus daemon.
pub fn run_portal() -> ExitCode {
    let fc_node = match gio::DBusNodeInfo::for_xml(FILE_CHOOSER_XML) {
        Ok(node) => node,
        Err(err) => {
            eprintln!("files-rs portal: invalid FileChooser XML: {err}");
            return ExitCode::FAILURE;
        }
    };
    let Some(fc_iface) = fc_node.lookup_interface(FILE_CHOOSER_IFACE) else {
        eprintln!("files-rs portal: missing {FILE_CHOOSER_IFACE} interface");
        return ExitCode::FAILURE;
    };

    let req_node = match gio::DBusNodeInfo::for_xml(REQUEST_XML) {
        Ok(node) => node,
        Err(err) => {
            eprintln!("files-rs portal: invalid Request XML: {err}");
            return ExitCode::FAILURE;
        }
    };
    let Some(req_iface) = req_node.lookup_interface(REQUEST_IFACE) else {
        eprintln!("files-rs portal: missing {REQUEST_IFACE} interface");
        return ExitCode::FAILURE;
    };

    let connection = match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("files-rs portal: failed to connect to session D-Bus: {err}");
            return ExitCode::FAILURE;
        }
    };

    let conn_for_handler = connection.clone();
    let req_iface_for_handler = req_iface.clone();
    let obj_reg = match connection
        .register_object(PORTAL_OBJECT_PATH, &fc_iface)
        .method_call(move |_, _, _, _, method_name, params, invocation| {
            let Some(method) = PortalMethod::parse(method_name) else {
                invocation.return_error(
                    gio::DBusError::UnknownMethod,
                    &format!("Unknown method: {method_name}"),
                );
                return;
            };
            handle_file_chooser_call(
                &conn_for_handler,
                &req_iface_for_handler,
                method,
                &params,
                invocation,
            );
        })
        .build()
    {
        Ok(id) => id,
        Err(err) => {
            eprintln!("files-rs portal: failed to register {PORTAL_OBJECT_PATH}: {err}");
            return ExitCode::FAILURE;
        }
    };

    let main_loop = glib::MainLoop::new(None, false);
    let quit_loop = main_loop.clone();
    let flags = gio::BusNameOwnerFlags::ALLOW_REPLACEMENT | gio::BusNameOwnerFlags::REPLACE;
    let owner = gio::bus_own_name_on_connection(
        &connection,
        PORTAL_BUS_NAME,
        flags,
        |_, _| {},
        move |_, _| quit_loop.quit(),
    );

    main_loop.run();

    gio::bus_unown_name(owner);
    let _ = connection.unregister_object(obj_reg);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn decode_c_path_and_filename_strip_nul_bytes() {
        assert_eq!(
            decode_c_path_bytes(b"/tmp/my folder\0"),
            Some(PathBuf::from("/tmp/my folder"))
        );
        assert_eq!(decode_c_path_bytes(b"\0"), None);
        assert_eq!(decode_c_path_bytes(b""), None);

        assert_eq!(
            decode_c_filename_bytes(b"report.pdf\0"),
            Some("report.pdf".to_string())
        );
        assert_eq!(
            decode_c_filename_bytes(b"/some/dir/notes.txt\0"),
            Some("notes.txt".to_string())
        );
        assert_eq!(decode_c_filename_bytes(b"..\0"), None);
    }

    #[test]
    fn mnemonic_underscores_collapse_properly() {
        assert_eq!(strip_mnemonic_underscores("_Open"), "Open");
        assert_eq!(strip_mnemonic_underscores("Save _As"), "Save As");
        assert_eq!(strip_mnemonic_underscores("Save__File"), "Save_File");
        assert_eq!(strip_mnemonic_underscores("選択(_S)"), "選択(S)");
    }

    #[test]
    fn unique_save_path_avoids_collisions() {
        let dir = TempDir::new().unwrap();
        let first = unique_save_path(dir.path(), "photo.png");
        assert_eq!(first, dir.path().join("photo.png"));

        fs::write(&first, b"a").unwrap();
        let second = unique_save_path(dir.path(), "photo.png");
        assert_eq!(second, dir.path().join("photo (2).png"));

        fs::write(&second, b"b").unwrap();
        let third = unique_save_path(dir.path(), "photo.png");
        assert_eq!(third, dir.path().join("photo (3).png"));

        let no_ext = dir.path().join("Makefile");
        fs::write(&no_ext, b"c").unwrap();
        assert_eq!(
            unique_save_path(dir.path(), "Makefile"),
            dir.path().join("Makefile (2)")
        );
    }

    #[test]
    fn last_folder_persistence_and_fallback_work() {
        let tmp = TempDir::new().unwrap();
        let work_dir = tmp.path().join("work");
        let fallback_dir = tmp.path().join("remembered");
        fs::create_dir(&work_dir).unwrap();
        fs::create_dir(&fallback_dir).unwrap();
        let store = tmp.path().join("portal-last-folders.json");

        save_last_folder_to(&store, "com.example.App", &fallback_dir);
        assert_eq!(
            load_last_folder_from(&store, "com.example.App"),
            Some(fallback_dir.clone())
        );
        assert_eq!(load_last_folder_from(&store, ""), None);

        // When current_folder is omitted, remembered folder is restored.
        let opts: HashMap<&str, glib::Variant> = HashMap::new();
        let params = (
            "/org/freedesktop/portal/desktop/request/1",
            "com.example.App",
            "",
            "Open File",
            opts,
        )
            .to_variant();
        let parsed = parse_request_with_store(PortalMethod::OpenFile, &params, &store).unwrap();
        assert_eq!(parsed.initial_directory, Some(fallback_dir));

        // When current_folder is provided and exists, it takes precedence.
        let mut cur_bytes = work_dir.to_string_lossy().as_bytes().to_vec();
        cur_bytes.push(0);
        let mut opts2: HashMap<&str, glib::Variant> = HashMap::new();
        opts2.insert("current_folder", cur_bytes.to_variant());
        let params2 = (
            "/org/freedesktop/portal/desktop/request/2",
            "com.example.App",
            "",
            "Open File",
            opts2,
        )
            .to_variant();
        let parsed2 = parse_request_with_store(PortalMethod::OpenFile, &params2, &store).unwrap();
        assert_eq!(parsed2.initial_directory, Some(work_dir));
    }

    #[test]
    fn build_picker_args_covers_all_portal_modes() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();

        let base = ParsedPortalRequest {
            method: PortalMethod::OpenFile,
            handle: "/req/1".to_string(),
            app_id: "app".to_string(),
            title: "Select Item".to_string(),
            accept_label: Some("Pick".to_string()),
            multiple: false,
            directory: false,
            initial_directory: Some(dir.clone()),
            initial_filename: None,
            save_files: Vec::new(),
            choices: Vec::new(),
            current_filter: None,
        };

        assert_eq!(
            build_picker_args(&base),
            vec![
                OsString::from("--choose-file"),
                OsString::from("--title"),
                OsString::from("Select Item"),
                OsString::from("--accept-label"),
                OsString::from("Pick"),
                OsString::from("--directory"),
                dir.as_os_str().to_os_string(),
            ]
        );

        let multi_files = ParsedPortalRequest {
            multiple: true,
            ..base.clone()
        };
        assert_eq!(build_picker_args(&multi_files)[0], "--choose-files");

        let single_dir = ParsedPortalRequest {
            directory: true,
            ..base.clone()
        };
        assert_eq!(build_picker_args(&single_dir)[0], "--choose-folder");

        let multi_dirs = ParsedPortalRequest {
            directory: true,
            multiple: true,
            ..base.clone()
        };
        assert_eq!(build_picker_args(&multi_dirs)[0], "--choose-folders");

        let save = ParsedPortalRequest {
            method: PortalMethod::SaveFile,
            initial_filename: Some("out.png".to_string()),
            ..base.clone()
        };
        let save_args = build_picker_args(&save);
        assert_eq!(save_args[0], "--save-file");
        assert!(save_args.windows(2).any(|w| w[0] == "--filename" && w[1] == "out.png"));

        let save_many = ParsedPortalRequest {
            method: PortalMethod::SaveFiles,
            ..base
        };
        assert_eq!(build_picker_args(&save_many)[0], "--choose-folder");
    }

    #[test]
    fn extract_choices_and_portal_reply_signature() {
        let mut opts: HashMap<&str, glib::Variant> = HashMap::new();
        let choices_in = vec![(
            "encoding".to_string(),
            "Encoding".to_string(),
            vec![
                ("utf8".to_string(), "UTF-8".to_string()),
                ("sjis".to_string(), "Shift-JIS".to_string()),
            ],
            "utf8".to_string(),
        )];
        opts.insert("choices", choices_in.to_variant());
        let params = (
            "/req/3",
            "com.example.App",
            "",
            "Save",
            opts,
        )
            .to_variant();
        let tmp = TempDir::new().unwrap();
        let parsed = parse_request_with_store(
            PortalMethod::SaveFile,
            &params,
            &tmp.path().join("none.json"),
        )
        .unwrap();
        assert_eq!(
            parsed.choices,
            vec![("encoding".to_string(), "utf8".to_string())]
        );

        let reply = build_portal_reply(
            RESPONSE_SUCCESS,
            vec!["file:///tmp/test.txt".to_string()],
            parsed.choices,
            Some(true),
            None,
        );
        assert_eq!(reply.type_().as_str(), "(ua{sv})");
    }
}
