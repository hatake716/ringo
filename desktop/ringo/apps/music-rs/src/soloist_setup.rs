//! Spotify Soloist の API キー登録と Spotify Connect のペアリング。

use std::cell::RefCell;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::thread;

use gtk::prelude::*;

use crate::common::home_dir;

const DASHBOARD: &str = "https://developer.spotify.com/dashboard/soloist";
const DEVICE: &str = "ミュージック";
const LAUNCHER: &str = "cliamp-music-soloist";
const INSTALLER: &str = "cliamp-music-soloist-install";

fn data_home() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| s.starts_with('/'))
        .unwrap_or_else(|| format!("{}/.local/share", home_dir()));
    PathBuf::from(base).join("cliamp-music")
}

fn mark_paired(dir: &Path) {
    let tmp = dir.join(format!(".paired-{}.tmp", std::process::id()));
    if fs::write(&tmp, b"").is_ok() {
        let _ = fs::rename(&tmp, dir.join("paired"));
    }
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
