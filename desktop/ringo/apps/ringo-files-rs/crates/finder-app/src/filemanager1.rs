//! D-Bus `org.freedesktop.FileManager1` service implemented by Files(RS).
//!
//! Runs as a lightweight GLib/GIO D-Bus daemon (`files-rs --file-manager-dbus`)
//! and spawns `files-rs` detached for `ShowFolders`, `ShowItems`, and
//! `ShowItemProperties`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use gio::prelude::*;

const FM1_BUS_NAME: &str = "org.freedesktop.FileManager1";
const FM1_OBJECT_PATH: &str = "/org/freedesktop/FileManager1";
const FM1_IFACE: &str = "org.freedesktop.FileManager1";

const FM1_XML: &str = r#"
<node>
  <interface name="org.freedesktop.FileManager1">
    <method name="ShowFolders">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItems">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItemProperties">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
  </interface>
</node>
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fm1Method {
    ShowFolders,
    ShowItems,
    ShowItemProperties,
}

impl Fm1Method {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "ShowFolders" => Some(Self::ShowFolders),
            "ShowItems" => Some(Self::ShowItems),
            "ShowItemProperties" => Some(Self::ShowItemProperties),
            _ => None,
        }
    }
}

fn fm1_executable() -> OsString {
    if let Some(override_bin) = std::env::var_os("FILES_RS_FM1_BIN").filter(|v| !v.is_empty()) {
        return override_bin;
    }
    if let Ok(exe) = std::env::current_exe() {
        return exe.into_os_string();
    }
    OsString::from("files-rs")
}

/// Converts a D-Bus URI string into a CLI argument (`file://` decoded to local
/// path when possible; virtual/remote URIs passed through verbatim).
pub fn uri_to_cli_arg(uri: &str) -> String {
    if let Some(path) = finder_model::uri_to_local_path(uri) {
        return path.to_string_lossy().into_owned();
    }
    if let Some(path) = gio::File::for_uri(uri).path() {
        return path.to_string_lossy().into_owned();
    }
    uri.to_string()
}

/// Builds invocations (argv lists) to execute for a `FileManager1` method call.
pub fn build_fm1_invocations(method_name: &str, uris: &[String]) -> Vec<Vec<String>> {
    let cleaned: Vec<&str> = uris
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Vec::new();
    }
    match Fm1Method::parse(method_name) {
        Some(Fm1Method::ShowFolders) => {
            vec![cleaned.into_iter().map(uri_to_cli_arg).collect()]
        }
        Some(Fm1Method::ShowItems) => cleaned
            .into_iter()
            .map(|u| {
                let arg = uri_to_cli_arg(u);
                if finder_model::is_non_native_uri(u) && PathBuf::from(&arg).is_relative() {
                    vec![arg]
                } else {
                    vec!["--select".to_string(), arg]
                }
            })
            .collect(),
        Some(Fm1Method::ShowItemProperties) => cleaned
            .into_iter()
            .map(|u| vec!["--properties".to_string(), uri_to_cli_arg(u)])
            .collect(),
        None => Vec::new(),
    }
}

fn spawn_fm1_command(args: &[String], startup_id: &str) -> Result<(), String> {
    let mut cmd = Command::new(fm1_executable());
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !startup_id.is_empty() {
        cmd.env("XDG_ACTIVATION_TOKEN", startup_id)
            .env("DESKTOP_STARTUP_ID", startup_id);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|err| format!("failed to spawn files-rs: {err}"))
}

fn handle_fm1_call(
    method_name: &str,
    params: &glib::Variant,
    invocation: gio::DBusMethodInvocation,
) {
    if Fm1Method::parse(method_name).is_none() {
        invocation.return_error(
            gio::DBusError::UnknownMethod,
            &format!("Unknown method: {method_name}"),
        );
        return;
    }

    let Some((uris, startup_id)) = params.get::<(Vec<String>, String)>() else {
        invocation.return_error(
            gio::DBusError::InvalidArgs,
            "Expected (as URIs, s StartupId)",
        );
        return;
    };

    for args in build_fm1_invocations(method_name, &uris) {
        if let Err(err) = spawn_fm1_command(&args, &startup_id) {
            eprintln!("files-rs filemanager1: {err}");
            invocation.return_error(gio::DBusError::Failed, &err);
            return;
        }
    }

    invocation.return_value(None);
}

/// Runs the `org.freedesktop.FileManager1` D-Bus service on the session bus.
pub fn run_file_manager_dbus() -> ExitCode {
    let node = match gio::DBusNodeInfo::for_xml(FM1_XML) {
        Ok(node) => node,
        Err(err) => {
            eprintln!("files-rs filemanager1: invalid XML: {err}");
            return ExitCode::FAILURE;
        }
    };
    let Some(iface) = node.lookup_interface(FM1_IFACE) else {
        eprintln!("files-rs filemanager1: missing {FM1_IFACE} interface");
        return ExitCode::FAILURE;
    };

    let connection = match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("files-rs filemanager1: failed to connect to session D-Bus: {err}");
            return ExitCode::FAILURE;
        }
    };

    let obj_reg = match connection
        .register_object(FM1_OBJECT_PATH, &iface)
        .method_call(move |_, _, _, _, method_name, params, invocation| {
            handle_fm1_call(method_name, &params, invocation);
        })
        .build()
    {
        Ok(id) => id,
        Err(err) => {
            eprintln!("files-rs filemanager1: failed to register {FM1_OBJECT_PATH}: {err}");
            return ExitCode::FAILURE;
        }
    };

    let main_loop = glib::MainLoop::new(None, false);
    let quit_loop = main_loop.clone();
    let flags = gio::BusNameOwnerFlags::ALLOW_REPLACEMENT | gio::BusNameOwnerFlags::REPLACE;
    let owner = gio::bus_own_name_on_connection(
        &connection,
        FM1_BUS_NAME,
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

    #[test]
    fn uri_to_cli_arg_decodes_file_uris_and_preserves_remote() {
        assert_eq!(
            uri_to_cli_arg("file:///home/takeshi/My%20Docs/note.txt"),
            "/home/takeshi/My Docs/note.txt"
        );
        assert_eq!(uri_to_cli_arg("trash:///"), "trash:///");
        assert_eq!(
            uri_to_cli_arg("smb://nas.local/media"),
            "smb://nas.local/media"
        );
    }

    #[test]
    fn build_fm1_invocations_handles_all_methods() {
        assert!(build_fm1_invocations("ShowFolders", &[]).is_empty());

        let folders = build_fm1_invocations(
            "ShowFolders",
            &[
                "file:///tmp/dir%20a".to_string(),
                "trash:///".to_string(),
            ],
        );
        assert_eq!(folders, vec![vec!["/tmp/dir a", "trash:///"]]);

        let items = build_fm1_invocations(
            "ShowItems",
            &[
                "file:///tmp/a.txt".to_string(),
                "smb://nas.local/share".to_string(),
            ],
        );
        assert_eq!(
            items,
            vec![
                vec!["--select", "/tmp/a.txt"],
                vec!["smb://nas.local/share"],
            ]
        );

        let props = build_fm1_invocations(
            "ShowItemProperties",
            &["file:///tmp/b.txt".to_string()],
        );
        assert_eq!(props, vec![vec!["--properties", "/tmp/b.txt"]]);
    }
}
