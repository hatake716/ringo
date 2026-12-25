use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gio::prelude::{AppInfoExt, FileExt, IconExt};

use crate::file_ops::absolute_lexical;
use crate::{AppEntry, NautilusScript, OpsError};

fn spawn_detached(mut cmd: Command) -> Result<(), OpsError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    std::thread::Builder::new()
        .name("finder-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        })
        .ok();
    Ok(())
}

fn program_on_path(program: &str) -> bool {
    if program.is_empty() {
        return false;
    }
    let p = Path::new(program);
    if program.contains('/') {
        return fs::metadata(p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(program);
        fs::metadata(candidate)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    })
}

fn path_to_uri(path: &Path) -> Result<String, OpsError> {
    let abs = absolute_lexical(path)?;
    Ok(gio::File::for_path(&abs).uri().to_string())
}

pub fn can_send_airdrop(paths: &[PathBuf], in_trash: bool) -> bool {
    if in_trash || paths.is_empty() {
        return false;
    }
    paths
        .iter()
        .all(|p| fs::metadata(p).map(|m| m.is_file()).unwrap_or(false))
}

pub fn open_airdrop(paths: &[PathBuf]) -> Result<(), OpsError> {
    if !can_send_airdrop(paths, false) {
        return Err(OpsError(
            "File Sharing requires one or more existing regular files outside Trash.".to_string(),
        ));
    }
    let mut abs_paths = Vec::with_capacity(paths.len());
    for path in paths {
        abs_paths.push(absolute_lexical(path)?);
    }
    let mut cmd = Command::new("airdrop");
    cmd.args(&abs_paths);
    spawn_detached(cmd)
}

pub fn open_path_default(path: &Path) -> Result<(), OpsError> {
    if fs::symlink_metadata(path).is_err() {
        return Err(OpsError(format!("Path does not exist: {}", path.display())));
    }
    let uri = path_to_uri(path)?;
    gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE)
        .map_err(|err| OpsError(format!("Failed to open default application: {err}")))
}

pub fn apps_for_mime(mime: &str) -> Vec<AppEntry> {
    if mime.is_empty() {
        return Vec::new();
    }
    let default_id = gio::AppInfo::default_for_type(mime, false)
        .and_then(|app| app.id().map(|s| s.to_string()));

    let mut seen = HashSet::new();
    let mut entries = Vec::new();

    for app in gio::AppInfo::all_for_type(mime) {
        let id = app
            .id()
            .map(|s| s.to_string())
            .unwrap_or_else(|| app.executable().to_string_lossy().into_owned());
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let is_default = default_id.as_deref() == Some(id.as_str());
        if !app.should_show() && !is_default {
            continue;
        }
        let name = app.display_name().to_string();
        let icon_name = app
            .icon()
            .and_then(|ic| IconExt::to_string(&ic))
            .map(|s| s.to_string())
            .unwrap_or_default();
        entries.push(AppEntry {
            id,
            name,
            icon_name,
            is_default,
        });
    }

    entries.sort_by(|a, b| b.is_default.cmp(&a.is_default));
    entries
}

pub fn launch_app_on_paths(app_id_or_exec: &str, paths: &[PathBuf]) -> Result<(), OpsError> {
    let trimmed = app_id_or_exec.trim();
    if trimmed.is_empty() {
        return Err(OpsError("Application identifier or command is empty".into()));
    }

    let mut abs_paths = Vec::with_capacity(paths.len());
    for path in paths {
        abs_paths.push(absolute_lexical(path)?);
    }

    let desktop_app = gio::DesktopAppInfo::new(trimmed)
        .or_else(|| {
            if !trimmed.ends_with(".desktop") && !trimmed.contains('/') {
                gio::DesktopAppInfo::new(&format!("{trimmed}.desktop"))
            } else {
                None
            }
        })
        .or_else(|| {
            let candidate = Path::new(trimmed);
            if trimmed.ends_with(".desktop") && candidate.is_file() {
                gio::DesktopAppInfo::from_filename(candidate)
            } else {
                None
            }
        });

    if let Some(app) = desktop_app {
        let gfiles: Vec<gio::File> = abs_paths.iter().map(gio::File::for_path).collect();
        return app
            .launch(&gfiles, gio::AppLaunchContext::NONE)
            .map_err(|err| OpsError(format!("Failed to launch {}: {err}", app.name())));
    }

    let mut cmd = Command::new(trimmed);
    cmd.args(&abs_paths);
    spawn_detached(cmd)
}

fn terminal_command(bin: &str, dir: &Path) -> Command {
    let dir_str = dir.to_string_lossy();
    let mut cmd = Command::new(bin);
    let base = Path::new(bin)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(bin);

    match base {
        "ringo-terminal" | "ghostty" | "kgx" | "gnome-console" | "gnome-terminal" => {
            cmd.arg(format!("--working-directory={dir_str}"));
        }
        "alacritty" => {
            cmd.arg("--working-directory").arg(dir);
        }
        "kitty" => {
            cmd.arg("--directory").arg(dir);
        }
        "wezterm" => {
            cmd.arg("start").arg("--cwd").arg(dir);
        }
        _ => {}
    }
    cmd.current_dir(dir);
    cmd
}

pub fn open_in_terminal(dir: &Path) -> Result<(), OpsError> {
    let meta = fs::metadata(dir)?;
    if !meta.is_dir() {
        return Err(OpsError(format!(
            "Target is not a directory: {}",
            dir.display()
        )));
    }
    let abs_dir = absolute_lexical(dir)?;

    if let Ok(env_term) = std::env::var("TERMINAL") {
        let term = env_term.trim();
        if !term.is_empty() && program_on_path(term) {
            return spawn_detached(terminal_command(term, &abs_dir));
        }
    }

    const CANDIDATES: &[&str] = &[
        "ringo-terminal",
        "ghostty",
        "alacritty",
        "kitty",
        "wezterm",
        "kgx",
        "gnome-console",
        "gnome-terminal",
        "xterm",
    ];
    for bin in CANDIDATES {
        if program_on_path(bin) {
            return spawn_detached(terminal_command(bin, &abs_dir));
        }
    }

    Err(OpsError(
        "No supported terminal emulator found on PATH.".to_string(),
    ))
}

pub fn launch_spotlight() -> Result<(), OpsError> {
    spawn_detached(Command::new("nix-spotlight"))
}

pub fn launch_online_accounts() -> Result<(), OpsError> {
    let mut cmd = Command::new("nixos-system-settings");
    cmd.args(["--panel", "online-accounts"]);
    spawn_detached(cmd)
}

pub fn open_remote_uri(url: &str) -> Result<Option<PathBuf>, OpsError> {
    let gfile = gio::File::for_uri(url);
    if let Some(path) = gfile.path() {
        return Ok(Some(path));
    }

    let mount_out = Command::new("gio").args(["mount", url]).output();
    if let Some(path) = gfile.path() {
        return Ok(Some(path));
    }

    match mount_out {
        Ok(out) if out.status.success() => {
            if let Some(path) = gfile.path() {
                return Ok(Some(path));
            }
            if gio::AppInfo::launch_default_for_uri(url, gio::AppLaunchContext::NONE).is_ok() {
                return Ok(None);
            }
            Ok(None)
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if gio::AppInfo::launch_default_for_uri(url, gio::AppLaunchContext::NONE).is_ok() {
                return Ok(None);
            }
            if stderr.is_empty() {
                Err(OpsError(format!("Failed to mount remote URI: {url}")))
            } else {
                Err(OpsError(format!("Failed to mount {url}: {stderr}")))
            }
        }
        Err(err) => {
            if gio::AppInfo::launch_default_for_uri(url, gio::AppLaunchContext::NONE).is_ok() {
                return Ok(None);
            }
            Err(OpsError(format!("Failed to run gio mount for {url}: {err}")))
        }
    }
}

pub(crate) fn nautilus_scripts_dir() -> PathBuf {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(data_home).join("nautilus/scripts");
    }
    finder_model::user_dirs()
        .home
        .join(".local/share/nautilus/scripts")
}

pub(crate) fn list_nautilus_scripts_in(scripts_dir: &Path) -> Vec<NautilusScript> {
    if !scripts_dir.is_dir() {
        return Vec::new();
    }
    let mut scripts = Vec::new();
    collect_scripts(scripts_dir, scripts_dir, &mut scripts);
    scripts.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    scripts
}

fn collect_scripts(root: &Path, dir: &Path, out: &mut Vec<NautilusScript>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_scripts(root, &path, out);
        } else if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(NautilusScript {
                    name: name_str.into_owned(),
                    relative_path: rel.to_path_buf(),
                    path,
                });
            }
        }
    }
}

pub fn list_nautilus_scripts() -> Vec<NautilusScript> {
    list_nautilus_scripts_in(&nautilus_scripts_dir())
}

pub fn run_nautilus_script(
    script: &Path,
    cwd: &Path,
    selected: &[PathBuf],
) -> Result<(), OpsError> {
    let script_meta = fs::metadata(script)?;
    if !script_meta.is_file() || (script_meta.permissions().mode() & 0o111 == 0) {
        return Err(OpsError(format!(
            "Nautilus script is not an executable file: {}",
            script.display()
        )));
    }
    let cwd_meta = fs::metadata(cwd)?;
    if !cwd_meta.is_dir() {
        return Err(OpsError(format!(
            "Working directory is not a directory: {}",
            cwd.display()
        )));
    }

    let abs_script = absolute_lexical(script)?;
    let abs_cwd = absolute_lexical(cwd)?;
    let current_uri = path_to_uri(&abs_cwd)?;

    let mut selected_paths_env = String::new();
    let mut selected_uris_env = String::new();
    let mut arg_names = Vec::with_capacity(selected.len());

    for path in selected {
        let abs = absolute_lexical(path)?;
        selected_paths_env.push_str(&abs.to_string_lossy());
        selected_paths_env.push('\n');
        selected_uris_env.push_str(&path_to_uri(&abs)?);
        selected_uris_env.push('\n');
        if let Some(name) = abs.file_name() {
            arg_names.push(name.to_os_string());
        }
    }

    let mut cmd = Command::new(&abs_script);
    cmd.current_dir(&abs_cwd)
        .env("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS", selected_paths_env)
        .env("NAUTILUS_SCRIPT_SELECTED_URIS", selected_uris_env)
        .env("NAUTILUS_SCRIPT_CURRENT_URI", current_uri)
        .args(&arg_names);
    spawn_detached(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    #[test]
    fn can_send_airdrop_truth_table() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("photo.jpg");
        let subdir = dir.path().join("subdir");
        fs::write(&file, b"img").unwrap();
        fs::create_dir(&subdir).unwrap();
        let link_to_file = dir.path().join("link_file.jpg");
        let link_to_dir = dir.path().join("link_dir");
        let broken = dir.path().join("broken");
        std::os::unix::fs::symlink(&file, &link_to_file).unwrap();
        std::os::unix::fs::symlink(&subdir, &link_to_dir).unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing"), &broken).unwrap();

        assert!(!can_send_airdrop(&[], false));
        assert!(!can_send_airdrop(std::slice::from_ref(&file), true));
        assert!(can_send_airdrop(std::slice::from_ref(&file), false));
        assert!(can_send_airdrop(&[file.clone(), link_to_file], false));
        assert!(!can_send_airdrop(&[subdir], false));
        assert!(!can_send_airdrop(&[file.clone(), link_to_dir], false));
        assert!(!can_send_airdrop(&[broken], false));
        assert!(!can_send_airdrop(&[dir.path().join("does_not_exist")], false));
    }

    #[test]
    fn nautilus_scripts_listing_and_execution_env() {
        let dir = TempDir::new().unwrap();
        let scripts_dir = dir.path().join("scripts");
        let work_dir = dir.path().join("work");
        fs::create_dir_all(scripts_dir.join("Utils")).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        let non_exec = scripts_dir.join("ignored.sh");
        fs::write(&non_exec, "#!/bin/sh\necho no\n").unwrap();

        let out_file = dir.path().join("env_dump.txt");
        let script = scripts_dir.join("Utils/Dump Env");
        let body = format!(
            "#!/bin/sh\nprintf '%s|%s|%s' \"$NAUTILUS_SCRIPT_SELECTED_FILE_PATHS\" \"$NAUTILUS_SCRIPT_SELECTED_URIS\" \"$NAUTILUS_SCRIPT_CURRENT_URI\" > \"{}\"\n",
            out_file.display()
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let found = list_nautilus_scripts_in(&scripts_dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Dump Env");
        assert_eq!(found[0].relative_path, PathBuf::from("Utils/Dump Env"));

        let target = work_dir.join("hello world.txt");
        fs::write(&target, b"hi").unwrap();
        run_nautilus_script(&script, &work_dir, std::slice::from_ref(&target)).unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while !out_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Wait briefly for shell to finish flushing
        std::thread::sleep(Duration::from_millis(50));
        let dumped = fs::read_to_string(&out_file).unwrap();
        assert!(dumped.contains(&target.to_string_lossy().to_string()));
        assert!(dumped.contains("hello%20world.txt"));
        assert!(dumped.contains(&format!("file://{}", work_dir.display())));
    }
}
