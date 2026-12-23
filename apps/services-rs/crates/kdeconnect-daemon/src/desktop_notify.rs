use futures_util::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::zvariant::Value;
use zbus::MatchRule;

const NOTIFY_DEST: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFY_IFACE: &str = "org.freedesktop.Notifications";

#[derive(Clone)]
pub enum NotifyCallback {
    Pairing {
        device_id: String,
    },
    PhoneNotification {
        device_id: String,
        internal_id: String,
    },
}

#[derive(Clone)]
pub struct DesktopNotifier {
    conn: zbus::Connection,
    pending: Arc<Mutex<HashMap<u32, NotifyCallback>>>,
}

impl DesktopNotifier {
    pub fn new(conn: zbus::Connection) -> Self {
        Self {
            conn,
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn spawn_listener<F>(
        &self,
        on_action: F,
    ) where
        F: Fn(NotifyCallback, String) + Send + Sync + 'static,
    {
        let conn = self.conn.clone();
        let pending = Arc::clone(&self.pending);
        let cb = Arc::new(on_action);
        tokio::spawn(async move {
            let rule_act = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(NOTIFY_IFACE)
                .unwrap()
                .member("ActionInvoked")
                .unwrap()
                .path(NOTIFY_PATH)
                .unwrap()
                .build();
            let rule_close = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(NOTIFY_IFACE)
                .unwrap()
                .member("NotificationClosed")
                .unwrap()
                .path(NOTIFY_PATH)
                .unwrap()
                .build();
            let Ok(mut s_act) = zbus::MessageStream::for_match_rule(rule_act, &conn, Some(64)).await
            else {
                return;
            };
            let Ok(mut s_close) =
                zbus::MessageStream::for_match_rule(rule_close, &conn, Some(64)).await
            else {
                return;
            };

            loop {
                tokio::select! {
                    Some(msg_res) = s_act.next() => {
                        if let Ok(msg) = msg_res {
                            if let Ok((nid, action_key)) = msg.body().deserialize::<(u32, String)>() {
                                let entry = pending.lock().await.get(&nid).cloned();
                                if let Some(meta) = entry {
                                    cb(meta, action_key);
                                }
                            }
                        }
                    }
                    Some(msg_res) = s_close.next() => {
                        if let Ok(msg) = msg_res {
                            if let Ok((nid, _reason)) = msg.body().deserialize::<(u32, u32)>() {
                                pending.lock().await.remove(&nid);
                            }
                        }
                    }
                    else => break,
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn notify(
        &self,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
        callback: Option<NotifyCallback>,
    ) -> Option<u32> {
        let actions_vec: Vec<&str> = actions.to_vec();
        let reply = self
            .conn
            .call_method(
                Some(NOTIFY_DEST),
                NOTIFY_PATH,
                Some(NOTIFY_IFACE),
                "Notify",
                &(
                    "KDE Connect",
                    replaces_id,
                    app_icon,
                    summary,
                    body,
                    actions_vec,
                    hints,
                    expire_timeout,
                ),
            )
            .await
            .ok()?;
        let nid = reply.body().deserialize::<u32>().ok()?;
        if let Some(cb) = callback {
            self.pending.lock().await.insert(nid, cb);
        }
        Some(nid)
    }

    pub async fn close_notification(&self, id: u32) {
        self.pending.lock().await.remove(&id);
        let _ = self
            .conn
            .call_method(
                Some(NOTIFY_DEST),
                NOTIFY_PATH,
                Some(NOTIFY_IFACE),
                "CloseNotification",
                &(id,),
            )
            .await;
    }

    pub async fn send_simple(&self, summary: &str, body: &str, icon: &str) {
        let mut hints = HashMap::new();
        hints.insert("desktop-entry", Value::from("org.kde.kdeconnect.daemon"));
        let _ = self
            .notify(0, icon, summary, body, &[], hints, 5000, None)
            .await;
    }
}

pub fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
