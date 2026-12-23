use futures_util::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use zbus::zvariant::OwnedValue;
use zbus::MatchRule;

const CLIPCAT_DEST: &str = "org.clipcat.clipcat";
const MANAGER_PATH: &str = "/org/clipcat/clipcat/manager";
const MANAGER_IFACE: &str = "org.clipcat.clipcat.Manager";
const CLIPBOARD_KIND_CLIPBOARD: u32 = 0;

#[derive(Default)]
pub struct EchoGuard {
    last_received_from_remote: Option<String>,
    last_received_at: Option<std::time::Instant>,
    last_sent: Option<String>,
}

impl EchoGuard {
    pub fn record_remote(&mut self, text: &str) {
        self.last_received_from_remote = Some(text.to_string());
        self.last_received_at = Some(std::time::Instant::now());
        self.last_sent = Some(text.to_string());
    }

    pub fn should_broadcast_local(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if let (Some(rem), Some(at)) = (&self.last_received_from_remote, self.last_received_at) {
            if rem == text && at.elapsed() < std::time::Duration::from_secs(5) {
                return false;
            }
        }
        if self.last_sent.as_deref() == Some(text) {
            return false;
        }
        self.last_sent = Some(text.to_string());
        true
    }
}

pub async fn get_current_clipboard_text(conn: &zbus::Connection) -> Option<String> {
    let reply = conn
        .call_method(
            Some(CLIPCAT_DEST),
            MANAGER_PATH,
            Some(MANAGER_IFACE),
            "GetCurrentClip",
            &(CLIPBOARD_KIND_CLIPBOARD,),
        )
        .await
        .ok()?;
    let (_id, data, mime, _kind, _ts): (u64, Vec<u8>, String, u32, i64) =
        reply.body().deserialize().ok()?;
    if mime.starts_with("image/") {
        return None;
    }
    String::from_utf8(data).ok().filter(|s| !s.is_empty())
}

pub async fn set_clipboard_text(
    conn: &zbus::Connection,
    guard: &Arc<Mutex<EchoGuard>>,
    text: &str,
) -> bool {
    {
        let mut g = guard.lock().await;
        g.record_remote(text);
    }
    let Ok(reply) = conn
        .call_method(
            Some(CLIPCAT_DEST),
            MANAGER_PATH,
            Some(MANAGER_IFACE),
            "Insert",
            &(
                CLIPBOARD_KIND_CLIPBOARD,
                text.as_bytes().to_vec(),
                "text/plain;charset=utf-8".to_string(),
            ),
        )
        .await
    else {
        return false;
    };
    let Ok(id) = reply.body().deserialize::<u64>() else {
        return false;
    };
    conn.call_method(
        Some(CLIPCAT_DEST),
        MANAGER_PATH,
        Some(MANAGER_IFACE),
        "Mark",
        &(id, CLIPBOARD_KIND_CLIPBOARD),
    )
    .await
    .is_ok()
}

pub fn spawn_clipboard_watcher(
    conn: zbus::Connection,
    guard: Arc<Mutex<EchoGuard>>,
    tx: mpsc::UnboundedSender<String>,
) {
    tokio::spawn(async move {
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus.Properties")
            .unwrap()
            .member("PropertiesChanged")
            .unwrap()
            .path(MANAGER_PATH)
            .unwrap()
            .build();

        let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &conn, Some(64)).await
        else {
            return;
        };

        while let Some(msg_res) = stream.next().await {
            let Ok(msg) = msg_res else {
                continue;
            };
            let Ok((iface, changed, _invalidated)) = msg
                .body()
                .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
            else {
                continue;
            };
            if iface != MANAGER_IFACE {
                continue;
            }
            if changed.contains_key("ClipboardTextContents") {
                if let Some(text) = get_current_clipboard_text(&conn).await {
                    let mut g = guard.lock().await;
                    if g.should_broadcast_local(&text) {
                        let _ = tx.send(text);
                    }
                }
            }
        }
    });
}
