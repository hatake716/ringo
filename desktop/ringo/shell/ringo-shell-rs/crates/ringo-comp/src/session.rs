//! Session lifecycle: systemd `sd_notify`, environment export,
//! and `ringo-shell-ui` child process supervisor with bounded exponential backoff.

use std::os::unix::net::UnixDatagram;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static SCOPE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Sends a notification payload (e.g. `READY=1`, `STOPPING=1`) to `$NOTIFY_SOCKET` without libsystemd.
pub fn sd_notify(state: &str) {
    let Some(sock_path) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let s = sock_path.to_string_lossy();
    if s.is_empty() {
        return;
    }
    let Ok(sock) = UnixDatagram::unbound() else {
        return;
    };
    let path = if let Some(rest) = s.strip_prefix('@') {
        // Abstract socket namespace
        let mut bytes = vec![0u8];
        bytes.extend_from_slice(rest.as_bytes());
        let _ = bytes;
        return;
    } else {
        std::path::PathBuf::from(sock_path)
    };
    if let Err(err) = sock.send_to(state.as_bytes(), path) {
        tracing::debug!("sd_notify failed: {err}");
    }
}

/// Exports session environment variables to `systemd --user` and D-Bus activation
/// so XDG autostart apps (including `fcitx5`) inherit `WAYLAND_DISPLAY` and `DISPLAY`
/// from launch.
pub fn export_session_environment(wayland_display: &str, x11_display: Option<&str>) {
    let gtk_im = std::env::var("GTK_IM_MODULE").unwrap_or_else(|_| "fcitx".to_string());
    let qt_im = std::env::var("QT_IM_MODULE").unwrap_or_else(|_| "fcitx".to_string());
    let xmod = std::env::var("XMODIFIERS").unwrap_or_else(|_| "@im=fcitx".to_string());

    let mut pairs: Vec<(&str, String)> = vec![
        ("WAYLAND_DISPLAY", wayland_display.to_string()),
        ("XDG_CURRENT_DESKTOP", "Ringo".to_string()),
        ("XDG_SESSION_TYPE", "wayland".to_string()),
        ("XDG_SESSION_DESKTOP", "ringo".to_string()),
        ("GTK_IM_MODULE", gtk_im),
        ("QT_IM_MODULE", qt_im),
        ("XMODIFIERS", xmod),
    ];
    if let Some(d) = x11_display {
        pairs.push(("DISPLAY", d.to_string()));
    }
    for key in [
        "LANG",
        "LANGUAGE",
        "LC_ADDRESS",
        "LC_IDENTIFICATION",
        "LC_MEASUREMENT",
        "LC_MONETARY",
        "LC_NAME",
        "LC_NUMERIC",
        "LC_PAPER",
        "LC_TELEPHONE",
        "LC_TIME",
    ] {
        if let Ok(val) = std::env::var(key) {
            if !val.is_empty() {
                pairs.push((key, val));
            }
        }
    }

    for (k, v) in &pairs {
        std::env::set_var(k, v);
    }

    // 1. Push into systemd --user manager environment.
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", "import-environment"]);
    for (k, _) in &pairs {
        cmd.arg(k);
    }
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    // 2. Push into D-Bus activation environment.
    let mut dbus_cmd = Command::new("dbus-update-activation-environment");
    dbus_cmd.arg("--systemd");
    for (k, v) in &pairs {
        dbus_cmd.arg(format!("{k}={v}"));
    }
    let _ = dbus_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Raises `RLIMIT_NOFILE` to the hard limit (matching Mutter/GNOME Shell behavior).
pub fn raise_nofile_limit() {
    unsafe {
        let mut rlim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) == 0 && rlim.rlim_cur < rlim.rlim_max {
            rlim.rlim_cur = rlim.rlim_max;
            let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &rlim);
        }
    }
}

/// Supervises the companion `ringo-shell-ui` GTK4 layer-shell chrome process.
pub struct UiSupervisor {
    enabled: bool,
    child: Option<Child>,
    wayland_display: String,
    ipc_socket: String,
    restart_attempts: u32,
    next_spawn_at: Option<Instant>,
}

impl UiSupervisor {
    pub fn new(enabled: bool, wayland_display: String, ipc_socket: String) -> Self {
        Self {
            enabled,
            child: None,
            wayland_display,
            ipc_socket,
            restart_attempts: 0,
            next_spawn_at: None,
        }
    }

    pub fn spawn_if_needed(&mut self) {
        if !self.enabled {
            return;
        }
        if let Some(child) = &mut self.child {
            match child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => {
                    tracing::warn!("ringo-shell-ui exited with {status}");
                    self.child = None;
                    let delay = Duration::from_secs((1u64 << self.restart_attempts.min(4)).min(16));
                    self.restart_attempts = self.restart_attempts.saturating_add(1);
                    self.next_spawn_at = Some(Instant::now() + delay);
                }
                Err(err) => {
                    tracing::warn!("ringo-shell-ui try_wait failed: {err}");
                    self.child = None;
                }
            }
        }

        if let Some(at) = self.next_spawn_at {
            if Instant::now() < at {
                return;
            }
            self.next_spawn_at = None;
        }

        let bin = std::env::var("RINGO_SHELL_UI_BIN")
            .unwrap_or_else(|_| "ringo-shell-ui".to_string());
        match Command::new(&bin)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .env("RINGO_SHELL_IPC", &self.ipc_socket)
            .env("GDK_BACKEND", "wayland")
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                tracing::info!("spawned {bin} (pid {})", child.id());
                self.child = Some(child);
                if self.restart_attempts > 0 {
                    // Reset backoff on clean respawn after stable run check later.
                    self.restart_attempts = self.restart_attempts.saturating_sub(1);
                }
            }
            Err(err) => {
                tracing::error!("failed to spawn {bin}: {err}");
                let delay = Duration::from_secs((1u64 << self.restart_attempts.min(4)).min(16));
                self.restart_attempts = self.restart_attempts.saturating_add(1);
                self.next_spawn_at = Some(Instant::now() + delay);
            }
        }
    }

    pub fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id() as libc::pid_t;
            unsafe {
                let _ = libc::kill(pid, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
    }
}

impl Drop for UiSupervisor {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Sanitizes an app identifier or command hint into a valid systemd scope unit name.
pub fn sanitize_scope_unit_name(hint: &str, pid: u32, seq: u64) -> String {
    let base = hint.rsplit('/').next().unwrap_or(hint);
    let trimmed = base.strip_suffix(".desktop").unwrap_or(base);
    let mut clean = String::with_capacity(trimmed.len().min(36));
    let mut last_dash = false;
    for ch in trimmed.chars() {
        let ok = ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-';
        if ok {
            clean.push(ch);
            last_dash = ch == '-';
        } else if !last_dash && !clean.is_empty() {
            clean.push('-');
            last_dash = true;
        }
        if clean.len() >= 36 {
            break;
        }
    }
    let clean = clean.trim_matches(|c| c == '-' || c == '.');
    let label = if clean.is_empty() { "app" } else { clean };
    format!("app-ringo-{label}-{pid}-{seq}.scope")
}

/// Spawns a desktop GUI application detached inside its own `app.slice` systemd user scope
/// so per-app memory accounting and OOM killing never target `org.ringo.Shell@user.service`.
pub fn spawn_detached_scoped(unit_hint: &str, cmd_line: &str, extra_env: &[(&str, &str)]) {
    let seq = SCOPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let unit = sanitize_scope_unit_name(unit_hint, std::process::id(), seq);
    let mut cmd = Command::new("sh");
    cmd.args([
        "-c",
        "( if command -v systemd-run >/dev/null 2>&1 && [ -S \"${XDG_RUNTIME_DIR:-/nonexistent}/bus\" ]; then exec systemd-run --user --scope --slice=app.slice --unit=\"$2\" -- sh -c \"$1\"; else exec sh -c \"$1\"; fi ) </dev/null >/dev/null 2>&1 &",
        "ringo-scope",
        cmd_line,
        &unit,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("ringo-reaper".to_string())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(err) => {
            tracing::warn!("failed to spawn scoped `{cmd_line}`: {err}");
        }
    }
}

/// Spawns a desktop application command detached so it outlives shell restarts
/// and avoids leaving zombie children under `ringo-shell`.
pub fn spawn_detached(cmd_line: &str, extra_env: &[(&str, &str)]) {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "( sh -c \"$1\" </dev/null >/dev/null 2>&1 & )", "ringo-launch", cmd_line])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("ringo-reaper".to_string())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(err) => {
            tracing::warn!("failed to spawn `{cmd_line}`: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_scope_unit_names() {
        assert_eq!(
            sanitize_scope_unit_name("org.ringo.FilesRs.desktop", 42, 7),
            "app-ringo-org.ringo.FilesRs-42-7.scope"
        );
        assert_eq!(
            sanitize_scope_unit_name("/nix/store/foo/my app@1!.desktop", 10, 2),
            "app-ringo-my-app-1-10-2.scope"
        );
        assert_eq!(
            sanitize_scope_unit_name("", 99, 1),
            "app-ringo-app-99-1.scope"
        );
        let long_name = "a".repeat(80);
        let unit = sanitize_scope_unit_name(&long_name, 5, 3);
        assert!(unit.starts_with("app-ringo-"));
        assert!(unit.ends_with("-5-3.scope"));
        assert!(unit.len() <= "app-ringo-".len() + 36 + "-5-3.scope".len());
    }
}
