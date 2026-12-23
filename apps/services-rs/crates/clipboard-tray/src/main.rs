//! clipcat クリップボード履歴のシステムトレイコンパニオン。
//!
//! macOS テーマの AppIndicator アイコン設定 (`CopyQ_copyq` -> `macos-tray-clipboard-symbolic`)
//! を維持しつつ、`org.clipcat.clipcat` D-Bus API 経由で最近の履歴をメニューに表示して再コピー・消去する。

use futures_util::StreamExt;
use ksni::{Category, MenuItem, ToolTip, Tray, TrayMethods};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

const CLIPCAT_DEST: &str = "org.clipcat.clipcat";
const MANAGER_PATH: &str = "/org/clipcat/clipcat/manager";
const MANAGER_IFACE: &str = "org.clipcat.clipcat.Manager";
const HISTORY_PATH: &str = "/org/clipcat/clipcat/history";
const HISTORY_IFACE: &str = "org.clipcat.clipcat.History";
const CLIPBOARD_KIND_CLIPBOARD: u32 = 0;

const PREVIEW_FETCH_LEN: u64 = 100;
const MAX_MENU_ITEMS: usize = 15;
const MAX_LABEL_CHARS: usize = 48;

type RawClipListItem = (u64, String, u32, i64, String);

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClipEntry {
    id: u64,
    label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TrayState {
    entries: Vec<ClipEntry>,
    available: bool,
}

#[derive(Debug)]
enum Action {
    Promote(u64),
    Clear,
    Refresh,
}

/// D-Bus `org.clipcat.clipcat.Manager.List` を呼び出し、履歴一覧を取得する。
async fn fetch_clip_list(conn: &zbus::Connection) -> Option<Vec<ClipEntry>> {
    let reply = conn
        .call_method(
            Some(CLIPCAT_DEST),
            MANAGER_PATH,
            Some(MANAGER_IFACE),
            "List",
            &(PREVIEW_FETCH_LEN,),
        )
        .await
        .ok()?;
    let raw_items: Vec<RawClipListItem> = reply.body().deserialize().ok()?;
    Some(build_entries(raw_items, MAX_MENU_ITEMS))
}

/// 選択した履歴項目をシステムクリップボードの先頭に昇格する。
async fn promote_clip(conn: &zbus::Connection, id: u64) -> bool {
    let Ok(reply) = conn
        .call_method(
            Some(CLIPCAT_DEST),
            MANAGER_PATH,
            Some(MANAGER_IFACE),
            "Mark",
            &(id, CLIPBOARD_KIND_CLIPBOARD),
        )
        .await
    else {
        return false;
    };
    reply.body().deserialize::<bool>().unwrap_or(false)
}

/// メモリ上と永続化履歴ファイルの両方からクリップボード履歴を消去する。
async fn clear_clips(conn: &zbus::Connection) -> bool {
    let manager_ok = conn
        .call_method(Some(CLIPCAT_DEST), MANAGER_PATH, Some(MANAGER_IFACE), "Clear", &())
        .await
        .is_ok();
    let history_ok = conn
        .call_method(Some(CLIPCAT_DEST), HISTORY_PATH, Some(HISTORY_IFACE), "Clear", &())
        .await
        .is_ok();
    manager_ok && history_ok
}

/// 生の履歴項目をタイムスタンプ降順に並べ替え、メニュー表示用に変換する。
fn build_entries(mut raw_items: Vec<RawClipListItem>, limit: usize) -> Vec<ClipEntry> {
    raw_items.sort_by(|a, b| b.3.cmp(&a.3));
    raw_items
        .into_iter()
        .take(limit)
        .map(|(id, mime, _kind, _ts, preview)| ClipEntry {
            id,
            label: format_entry_label(&preview, &mime, MAX_LABEL_CHARS),
        })
        .collect()
}

/// 空白を正規化・文字数制限したうえで `com.canonical.dbusmenu` 用に `_` をエスケープする。
fn format_entry_label(preview: &str, mime: &str, max_chars: usize) -> String {
    let normalized: String = preview.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = normalized.trim();
    let base = if trimmed.is_empty() {
        if mime.starts_with("image/") {
            format!("[画像 ({mime})]")
        } else {
            "(空のクリップ)".to_string()
        }
    } else if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let take = max_chars.saturating_sub(1);
        let mut s: String = trimmed.chars().take(take).collect();
        s.push('…');
        s
    };
    // DBusMenu は単一の `_` をニーモニック記号として消費するため切り詰め後に `___` ではなく `__` へ退避する
    base.replace('_', "__")
}

struct ClipboardTray {
    state: Arc<Mutex<TrayState>>,
    action_tx: mpsc::UnboundedSender<Action>,
}

impl Tray for ClipboardTray {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        // desktop/ringo/ui/dconf-settings.nix で macos-tray-clipboard-symbolic に紐付く識別子を維持
        "CopyQ_copyq".into()
    }

    fn title(&self) -> String {
        "クリップボード".into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn icon_name(&self) -> String {
        "edit-paste-symbolic".into()
    }

    fn tool_tip(&self) -> ToolTip {
        let st = self.state.lock().unwrap();
        let title = if !st.available {
            "クリップボード (待機中)".to_string()
        } else if st.entries.is_empty() {
            "クリップボード (履歴なし)".to_string()
        } else {
            format!("クリップボード ({} 件の履歴)", st.entries.len())
        };
        ToolTip {
            title,
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let st = self.state.lock().unwrap().clone();
        let mut items: Vec<MenuItem<Self>> = Vec::new();

        let header = if !st.available {
            "クリップボードデーモンに接続中…".to_string()
        } else if st.entries.is_empty() {
            "クリップボード履歴は空です".to_string()
        } else {
            format!("最近のクリップボード履歴（{}件）", st.entries.len())
        };

        items.push(
            ksni::menu::StandardItem {
                label: header,
                enabled: false,
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);

        for entry in st.entries {
            let id = entry.id;
            items.push(
                ksni::menu::StandardItem {
                    label: entry.label,
                    enabled: true,
                    activate: Box::new(move |this: &mut Self| {
                        let _ = this.action_tx.send(Action::Promote(id));
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        if st.available {
            items.push(MenuItem::Separator);
            items.push(
                ksni::menu::StandardItem {
                    label: "履歴をすべて消去".into(),
                    enabled: true,
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.action_tx.send(Action::Clear);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        } else {
            items.push(
                ksni::menu::StandardItem {
                    label: "再読込".into(),
                    enabled: true,
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.action_tx.send(Action::Refresh);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        items
    }
}

async fn refresh_once(
    conn: &zbus::Connection,
    state: &Arc<Mutex<TrayState>>,
    handle: &ksni::Handle<ClipboardTray>,
) {
    let next = match fetch_clip_list(conn).await {
        Some(entries) => TrayState {
            entries,
            available: true,
        },
        None => TrayState {
            entries: Vec::new(),
            available: false,
        },
    };
    let changed = {
        let mut cur = state.lock().unwrap();
        if *cur != next {
            *cur = next;
            true
        } else {
            false
        }
    };
    if changed {
        let _ = handle.update(|_| {}).await;
    }
}

fn spawn_dbus_watchers(conn: zbus::Connection, refresh_tx: mpsc::UnboundedSender<()>) {
    let owner_conn = conn.clone();
    let owner_tx = refresh_tx.clone();
    tokio::spawn(async move {
        if let Ok(dbus_proxy) = zbus::fdo::DBusProxy::new(&owner_conn).await {
            if let Ok(mut stream) = dbus_proxy
                .receive_name_owner_changed_with_args(&[(0, CLIPCAT_DEST)])
                .await
            {
                while stream.next().await.is_some() {
                    let _ = owner_tx.send(());
                }
            }
        }
    });

    tokio::spawn(async move {
        let mut stream = zbus::MessageStream::from(&conn);
        if let Ok(dbus_proxy) = zbus::fdo::DBusProxy::new(&conn).await {
            if let Ok(rule) = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(CLIPCAT_DEST)
                .and_then(|b| b.path(MANAGER_PATH))
                .map(|b| b.build())
            {
                let _ = dbus_proxy.add_match_rule(rule).await;
            }
        }
        while let Some(msg) = stream.next().await {
            if let Ok(msg) = msg {
                if let Some(member) = msg.header().member() {
                    if member.as_str() == "PropertiesChanged" {
                        let _ = refresh_tx.send(());
                    }
                }
            }
        }
    });
}

async fn run() -> ExitCode {
    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("clipboard-tray: セッション D-Bus 接続に失敗しました: {e}");
            return ExitCode::from(1);
        }
    };

    let initial = match fetch_clip_list(&conn).await {
        Some(entries) => TrayState {
            entries,
            available: true,
        },
        None => TrayState::default(),
    };
    let state = Arc::new(Mutex::new(initial));
    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<Action>();
    let (refresh_tx, mut refresh_rx) = mpsc::unbounded_channel::<()>();

    let tray = ClipboardTray {
        state: Arc::clone(&state),
        action_tx,
    };

    // GNOME Shell 起動直後は StatusNotifierWatcher が未公開の場合があるため、
    // assume_sni_available(true) で NameOwnerChanged による自動登録を待つ。
    let tray_handle = match tray.assume_sni_available(true).spawn().await {
        Ok(h) => h,
        Err(e) => {
            eprintln!("clipboard-tray: トレイ登録に失敗しました: {e}");
            return ExitCode::from(1);
        }
    };

    spawn_dbus_watchers(conn.clone(), refresh_tx);

    let mut sigterm = match signal(SignalKind::terminate()) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("clipboard-tray: SIGTERM ハンドラ登録に失敗しました: {e}");
            None
        }
    };
    let mut ticker = tokio::time::interval(Duration::from_secs(2));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                refresh_once(&conn, &state, &tray_handle).await;
            }
            Some(_) = refresh_rx.recv() => {
                while refresh_rx.try_recv().is_ok() {}
                refresh_once(&conn, &state, &tray_handle).await;
            }
            Some(action) = action_rx.recv() => {
                match action {
                    Action::Promote(id) => {
                        let _ = promote_clip(&conn, id).await;
                    }
                    Action::Clear => {
                        let _ = clear_clips(&conn).await;
                    }
                    Action::Refresh => {}
                }
                refresh_once(&conn, &state, &tray_handle).await;
            }
            _ = tokio::signal::ctrl_c() => break,
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => break,
        }
    }

    tray_handle.shutdown().await;
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("clipboard-tray: Tokio ランタイムの初期化に失敗しました: {e}");
            return ExitCode::from(1);
        }
    };
    rt.block_on(run())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_whitespace_empty_and_image_mime() {
        assert_eq!(
            format_entry_label("  multi\tline\n  text  ", "text/plain", 48),
            "multi line text"
        );
        assert_eq!(
            format_entry_label("   \n\t ", "text/plain", 48),
            "(空のクリップ)"
        );
        assert_eq!(
            format_entry_label("   ", "image/png", 48),
            "[画像 (image/png)]"
        );
    }

    #[test]
    fn truncates_before_escaping_underscores() {
        let long = "あ".repeat(60);
        let formatted = format_entry_label(&long, "text/plain", 10);
        assert_eq!(formatted.chars().count(), 10);
        assert!(formatted.ends_with('…'));

        let with_underscores = "foo_bar_baz_qux";
        assert_eq!(
            format_entry_label(with_underscores, "text/plain", 48),
            "foo__bar__baz__qux"
        );

        // 切り詰め境界に `_` が来ても切り詰め後に `__` へ置換されるため途中で割れない
        let cut = format_entry_label("abcd_efgh", "text/plain", 6);
        assert_eq!(cut, "abcd__…");
    }

    #[test]
    fn builds_entries_sorted_by_timestamp_desc_with_limit() {
        let raw: Vec<RawClipListItem> = (0..20)
            .map(|i| {
                (
                    100 + i as u64,
                    "text/plain".to_string(),
                    0,
                    1000 + i as i64,
                    format!("item_{i}"),
                )
            })
            .collect();
        let entries = build_entries(raw, 15);
        assert_eq!(entries.len(), 15);
        assert_eq!(entries[0].id, 119);
        assert_eq!(entries[0].label, "item__19");
        assert_eq!(entries[14].id, 105);
        assert_eq!(entries[14].label, "item__5");
    }
}
