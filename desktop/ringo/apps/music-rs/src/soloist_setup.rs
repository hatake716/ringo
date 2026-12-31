//! Spotify Soloist の API キー登録と Spotify Connect のペアリング。

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use gtk::prelude::*;

use crate::common::home_dir;

const DASHBOARD: &str = "https://developer.spotify.com/dashboard/soloist";
const DEVICE: &str = "ミュージック";
const LAUNCHER: &str = "cliamp-music-soloist";
const INSTALLER: &str = "cliamp-music-soloist-install";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoloistStatus {
    pub binary_installed: bool,
    pub has_api_key: bool,
    pub paired: bool,
    pub session_dir: PathBuf,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupProgress {
    Installing,
    SavingKey,
    WaitingForPair,
}

#[derive(Clone)]
pub struct SetupHandle {
    cancel: Arc<AtomicBool>,
    child_pid: Arc<Mutex<Option<u32>>>,
}

impl SetupHandle {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.child_pid.lock().unwrap() {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }
}

fn data_home() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| s.starts_with('/'))
        .unwrap_or_else(|| format!("{}/.local/share", home_dir()));
    PathBuf::from(base).join("cliamp-music")
}

pub fn parse_changelog_version(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## Release ") {
            let ver = rest.trim();
            if !ver.is_empty() {
                return Some(ver.to_string());
            }
        }
    }
    None
}

pub fn installed_version() -> Option<String> {
    let changelog = data_home().join("soloist").join("CHANGELOG.md");
    let raw = fs::read_to_string(changelog).ok()?;
    parse_changelog_version(&raw)
}

pub fn status() -> SoloistStatus {
    let root = data_home();
    let dir = root.join("soloist-session");
    let executable = root.join("soloist").join("soloist");
    SoloistStatus {
        binary_installed: executable.is_file(),
        has_api_key: dir.join("credentials").join("api_key").is_file(),
        paired: dir.join("paired").is_file(),
        session_dir: dir,
        version: if executable.is_file() {
            installed_version().unwrap_or_default()
        } else {
            String::new()
        },
    }
}

fn process_is_soloist(pid: u32) -> bool {
    let cmdline_path = format!("/proc/{pid}/cmdline");
    let Ok(bytes) = fs::read(cmdline_path) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    text.contains("soloist")
}

fn pid_exists(pid: libc::pid_t) -> bool {
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn stop_stale_soloist_in_session(dir: &Path) {
    let Ok(pid_raw) = fs::read_to_string(dir.join("soloist.pid")) else {
        return;
    };
    let Ok(pid) = pid_raw.trim().parse::<u32>() else {
        return;
    };
    if pid <= 1 || pid == std::process::id() || !process_is_soloist(pid) {
        return;
    }
    let c_pid = pid as libc::pid_t;
    unsafe {
        libc::kill(c_pid, libc::SIGTERM);
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(1500);
    while std::time::Instant::now() < deadline {
        if !pid_exists(c_pid) {
            return;
        }
        thread::sleep(Duration::from_millis(40));
    }
    unsafe {
        libc::kill(c_pid, libc::SIGKILL);
    }
    let kill_deadline = std::time::Instant::now() + Duration::from_millis(300);
    while std::time::Instant::now() < kill_deadline {
        if !pid_exists(c_pid) {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn unpair(clear_api_key: bool) -> Result<(), String> {
    let dir = data_home().join("soloist-session");
    stop_stale_soloist_in_session(&dir);
    match fs::remove_file(dir.join("paired")) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("ペアリング情報の削除に失敗しました: {e}")),
    }
    if clear_api_key {
        match fs::remove_file(dir.join("credentials").join("api_key")) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("API キーの削除に失敗しました: {e}")),
        }
    }
    Ok(())
}

fn mark_paired(dir: &Path) {
    let tmp = dir.join(format!(".paired-{}.tmp", std::process::id()));
    if fs::write(&tmp, b"").is_ok() {
        let _ = fs::rename(&tmp, dir.join("paired"));
    }
}

fn run_cancellable(
    mut cmd: Command,
    stdin_line: Option<&str>,
    cancel: &AtomicBool,
    child_pid: &Mutex<Option<u32>>,
    not_found_msg: &str,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("セットアップをキャンセルしました".to_string());
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    if stdin_line.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }

    let mut child = cmd.spawn().map_err(|_| not_found_msg.to_string())?;
    let pid = child.id();
    *child_pid.lock().unwrap() = Some(pid);

    if let Some(line) = stdin_line {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "{line}");
        }
    }

    let err_tail = Arc::new(Mutex::new(String::new()));
    let stderr_handle = child.stderr.take().map(|stderr| {
        let tail_c = Arc::clone(&err_tail);
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                let t = line.trim();
                if !t.is_empty() {
                    *tail_c.lock().unwrap() = t.to_string();
                }
            }
        })
    });

    let exit_status = loop {
        if cancel.load(Ordering::SeqCst) {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
            let _ = child.wait();
            *child_pid.lock().unwrap() = None;
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            return Err("セットアップをキャンセルしました".to_string());
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => thread::sleep(Duration::from_millis(80)),
            Err(e) => {
                *child_pid.lock().unwrap() = None;
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err(format!("プロセス待機に失敗しました: {e}"));
            }
        }
    };

    *child_pid.lock().unwrap() = None;
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }

    if cancel.load(Ordering::SeqCst) {
        return Err("セットアップをキャンセルしました".to_string());
    }
    if exit_status.success() {
        Ok(())
    } else {
        let detail = err_tail.lock().unwrap().clone();
        if detail.is_empty() {
            Err("処理に失敗しました".to_string())
        } else {
            Err(detail)
        }
    }
}

pub fn start_setup_async<P, D>(api_key: String, on_progress: P, on_done: D) -> SetupHandle
where
    P: Fn(SetupProgress) + 'static,
    D: FnOnce(Result<(), String>) + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    let child_pid = Arc::new(Mutex::new(None));
    let handle = SetupHandle {
        cancel: Arc::clone(&cancel),
        child_pid: Arc::clone(&child_pid),
    };

    enum SetupEvent {
        Progress(SetupProgress),
        Done(Result<(), String>),
    }

    let (tx, rx) = std::sync::mpsc::channel::<SetupEvent>();
    let dir = data_home().join("soloist-session");
    let executable = data_home().join("soloist").join("soloist");
    let trimmed_key = api_key.trim().to_string();

    let spawn_res = thread::Builder::new()
        .name("soloist-setup".to_string())
        .spawn(move || {
            let emit_prog = |step: SetupProgress| {
                let _ = tx.send(SetupEvent::Progress(step));
            };
            let result: Result<(), String> = (|| {
                let has_saved = dir.join("credentials").join("api_key").is_file();
                if trimmed_key.is_empty() && !has_saved {
                    return Err("Spotify for Developers で発行した Soloist API キーを入力してください".to_string());
                }
                fs::create_dir_all(&dir).map_err(|_| {
                    "Spotify の接続情報を保存するフォルダーを準備できませんでした".to_string()
                })?;
                let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
                stop_stale_soloist_in_session(&dir);

                if !executable.exists() {
                    emit_prog(SetupProgress::Installing);
                    run_cancellable(
                        Command::new(INSTALLER),
                        None,
                        &cancel,
                        &child_pid,
                        "Soloist のインストーラーが見つかりません。ミュージックを更新してください",
                    )
                    .map_err(|e| {
                        if e.contains("キャンセル") {
                            e
                        } else {
                            format!("Soloist のインストールに失敗しました: {e}")
                        }
                    })?;
                }

                if !trimmed_key.is_empty() {
                    emit_prog(SetupProgress::SavingKey);
                    let mut cmd = Command::new(LAUNCHER);
                    cmd.args(["setup-api-key", "--data-dir", &dir.to_string_lossy()]);
                    run_cancellable(
                        cmd,
                        Some(&trimmed_key),
                        &cancel,
                        &child_pid,
                        "Soloist の起動に失敗しました",
                    )
                    .map_err(|e| {
                        if e.contains("キャンセル") {
                            e
                        } else {
                            format!("API キーの保存に失敗しました: {e}")
                        }
                    })?;
                    let _ = fs::remove_file(dir.join("paired"));
                }

                emit_prog(SetupProgress::WaitingForPair);
                let mut pair_cmd = Command::new(LAUNCHER);
                pair_cmd.args([
                    "--pair",
                    "--device-name",
                    DEVICE,
                    "--data-dir",
                    &dir.to_string_lossy(),
                ]);
                run_cancellable(
                    pair_cmd,
                    None,
                    &cancel,
                    &child_pid,
                    "ペアリングを開始できませんでした",
                )
                .map_err(|e| {
                    if e.contains("キャンセル") {
                        e
                    } else if e.trim().is_empty() || e == "処理に失敗しました" {
                        "ペアリングが完了しませんでした。同じ Wi-Fi / LAN のスマホまたは PC の Spotify アプリで「ミュージック」を選んで再試行してください".to_string()
                    } else {
                        format!("ペアリングが完了しませんでした（{e}）。同じ Wi-Fi / LAN のスマホまたは PC の Spotify アプリで「ミュージック」を選んで再試行してください")
                    }
                })?;
                mark_paired(&dir);
                Ok(())
            })();
            let _ = tx.send(SetupEvent::Done(result));
        });

    let mut on_done_opt = Some(on_done);
    if let Err(err) = spawn_res {
        if let Some(done) = on_done_opt.take() {
            done(Err(format!("セットアップスレッドの起動に失敗しました: {err}")));
        }
        return handle;
    }

    glib::timeout_add_local(Duration::from_millis(40), move || loop {
        match rx.try_recv() {
            Ok(SetupEvent::Progress(step)) => on_progress(step),
            Ok(SetupEvent::Done(res)) => {
                if let Some(done) = on_done_opt.take() {
                    done(res);
                }
                return glib::ControlFlow::Break;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                return glib::ControlFlow::Continue;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if let Some(done) = on_done_opt.take() {
                    done(Err(
                        "セットアップ処理が予期せず終了しました".to_string(),
                    ));
                }
                return glib::ControlFlow::Break;
            }
        }
    });

    handle
}

pub fn start_update_async<D>(on_done: D) -> SetupHandle
where
    D: FnOnce(Result<Option<String>, String>) + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    let child_pid = Arc::new(Mutex::new(None));
    let handle = SetupHandle {
        cancel: Arc::clone(&cancel),
        child_pid: Arc::clone(&child_pid),
    };

    let (tx, rx) = std::sync::mpsc::channel::<Result<Option<String>, String>>();
    let dir = data_home().join("soloist-session");
    let spawn_res = thread::Builder::new()
        .name("soloist-update".to_string())
        .spawn(move || {
            let res = (|| {
                stop_stale_soloist_in_session(&dir);
                run_cancellable(
                    Command::new(INSTALLER),
                    None,
                    &cancel,
                    &child_pid,
                    "Soloist のインストーラーが見つかりません。ミュージックを更新してください",
                )
                .map_err(|e| {
                    if e.contains("キャンセル") {
                        e
                    } else {
                        format!("Soloist の更新に失敗しました: {e}")
                    }
                })?;
                Ok(installed_version())
            })();
            let _ = tx.send(res);
        });

    let mut on_done_opt = Some(on_done);
    if let Err(err) = spawn_res {
        if let Some(done) = on_done_opt.take() {
            done(Err(format!("更新スレッドの起動に失敗しました: {err}")));
        }
        return handle;
    }

    glib::timeout_add_local(Duration::from_millis(40), move || match rx.try_recv() {
        Ok(res) => {
            if let Some(done) = on_done_opt.take() {
                done(res);
            }
            glib::ControlFlow::Break
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            if let Some(done) = on_done_opt.take() {
                done(Err("更新処理が予期せず終了しました".to_string()));
            }
            glib::ControlFlow::Break
        }
    });

    handle
}

pub fn present_soloist_setup<F: Fn() + 'static>(
    parent: Option<&adw::ApplicationWindow>,
    on_paired: F,
) {
    let win = gtk::Window::builder()
        .title("Spotify の再生設定")
        .default_width(460)
        .resizable(false)
        .modal(true)
        .build();
    if let Some(p) = parent {
        win.set_transient_for(Some(p));
        win.set_destroy_with_parent(true);
    }

    let dir = data_home().join("soloist-session");
    let executable = data_home().join("soloist").join("soloist");
    let has_key = dir.join("credentials").join("api_key").is_file();
    let paired = dir.join("paired").is_file();

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 12);
    vbox.set_margin_top(20);
    vbox.set_margin_bottom(20);
    vbox.set_margin_start(20);
    vbox.set_margin_end(20);
    win.set_child(Some(&vbox));

    let key = gtk::PasswordEntry::builder().show_peek_icon(true).build();
    let label = gtk::Label::builder()
        .label("Spotify Soloist の API キー")
        .xalign(0.0)
        .mnemonic_widget(&key)
        .build();
    vbox.append(&label);
    vbox.append(&key);

    let link = gtk::LinkButton::with_label(DASHBOARD, "Spotify for Developers でキーを発行");
    link.set_halign(gtk::Align::Start);
    vbox.append(&link);

    let status = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .max_width_chars(48)
        .build();
    vbox.append(&status);

    let submit = gtk::Button::with_label(if has_key && paired {
        "ペアリングし直す"
    } else {
        "ペアリングを開始"
    });
    submit.add_css_class("suggested-action");
    submit.set_halign(gtk::Align::End);
    vbox.append(&submit);
    win.set_default_widget(Some(&submit));

    status.set_text(if has_key && paired {
        "このPCは Spotify に接続済みです。アカウントを切り替える場合はペアリングし直してください。"
    } else if has_key {
        "保存済みのキーを使います。変更するときだけ新しいキーを入力してください。"
    } else {
        "自分の Spotify Soloist API キーを入力してください。"
    });

    let running: Rc<RefCell<Option<Child>>> = Rc::new(RefCell::new(None));
    let on_paired: Rc<dyn Fn()> = Rc::new(on_paired);

    let start_flow = {
        let win = win.clone();
        let key = key.clone();
        let status = status.clone();
        let submit = submit.clone();
        let running = Rc::clone(&running);
        let on_paired = Rc::clone(&on_paired);
        move || {
            if running.borrow().is_some() {
                return;
            }
            let api_key = key.text().trim().to_string();
            let has_saved = dir.join("credentials").join("api_key").is_file();
            if api_key.is_empty() && !has_saved {
                status.set_text("Spotify for Developers で発行した Soloist API キーを入力してください。");
                key.grab_focus();
                return;
            }
            if fs::create_dir_all(&dir).is_err() {
                status.set_text("Spotify の接続情報を保存するフォルダーを準備できませんでした。");
                return;
            }
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            submit.set_sensitive(false);
            key.set_sensitive(false);
            status.set_text("Spotify Soloist の設定とペアリングを実行しています…");

            let dir_c = dir.clone();
            let exe_c = executable.clone();
            let win_w = win.downgrade();
            let status_w = status.downgrade();
            let submit_w = submit.downgrade();
            let key_w = key.downgrade();
            struct SendDone(Option<Box<dyn FnOnce(Result<(), String>)>>);
            unsafe impl Send for SendDone {}
            let paired_c = Rc::clone(&on_paired);
            let done = SendDone(Some(Box::new(move |result| {
                let (Some(st_lbl), Some(sub), Some(k)) =
                    (status_w.upgrade(), submit_w.upgrade(), key_w.upgrade())
                else {
                    return;
                };
                sub.set_sensitive(true);
                k.set_sensitive(true);
                match result {
                    Ok(()) => {
                        st_lbl.set_text("Spotify と接続しました。");
                        sub.set_label("閉じる");
                        paired_c();
                        if let Some(w) = win_w.upgrade() {
                            w.close();
                        }
                    }
                    Err(msg) => {
                        st_lbl.set_text(&msg);
                    }
                }
            })));

            let _ = thread::Builder::new()
                .name("soloist-setup".to_string())
                .spawn(move || {
                    let result: Result<(), String> = (|| {
                        if !exe_c.exists() {
                            let st = Command::new(INSTALLER)
                                .status()
                                .map_err(|_| "Soloist のインストーラーが見つかりません。ミュージックを更新してください。".to_string())?;
                            if !st.success() {
                                return Err("Soloist のインストールに失敗しました。".to_string());
                            }
                        }
                        if !api_key.is_empty() {
                            let mut child = Command::new(LAUNCHER)
                                .args(["setup-api-key", "--data-dir", &dir_c.to_string_lossy()])
                                .stdin(Stdio::piped())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .spawn()
                                .map_err(|_| "Soloist の起動に失敗しました。".to_string())?;
                            if let Some(mut stdin) = child.stdin.take() {
                                let _ = writeln!(stdin, "{api_key}");
                            }
                            let st = child.wait().map_err(|_| "API キーの保存に失敗しました。".to_string())?;
                            if !st.success() {
                                return Err("API キーの保存に失敗しました。".to_string());
                            }
                            let _ = fs::remove_file(dir_c.join("paired"));
                        }
                        let st = Command::new(LAUNCHER)
                            .args(["--pair", "--device-name", DEVICE, "--data-dir", &dir_c.to_string_lossy()])
                            .status()
                            .map_err(|_| "ペアリングを開始できませんでした。".to_string())?;
                        if !st.success() {
                            return Err("ペアリングが完了しませんでした。Spotify アプリから「ミュージック」を選んで再試行してください。".to_string());
                        }
                        mark_paired(&dir_c);
                        Ok(())
                    })();

                    glib::idle_add_once(move || {
                        let mut w = done;
                        if let Some(f) = w.0.take() {
                            f(result);
                        }
                    });
                });
        }
    };

    let sf_btn = start_flow.clone();
    submit.connect_clicked(move |_| sf_btn());
    key.connect_activate(move |_| start_flow());

    win.present();
}

#[cfg(test)]
mod tests {
    use super::parse_changelog_version;

    #[test]
    fn parse_changelog_version_extracts_latest_release() {
        let sample = "# Soloist Changelog\n\n## Release v2.1.1\n\n## Release v2.1.0\n";
        assert_eq!(parse_changelog_version(sample).as_deref(), Some("v2.1.1"));

        let legacy = "# Soloist Changelog\n\n## Release v1.4.0\n";
        assert_eq!(parse_changelog_version(legacy).as_deref(), Some("v1.4.0"));

        assert_eq!(parse_changelog_version("no release header"), None);
    }
}
