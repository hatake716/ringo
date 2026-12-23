//! Orbit Global Menu (`space.unmade.GlobalMenu` / `com.canonical.AppMenu.Registrar`)
//! 非同期 Rust デーモン。
//!
//! Python 3 + PyGObject + python-dbus で動作していた 3 プロセスを 1 つの非同期デーモンへ置換し、
//! `org.gtk.Menus` / `org.gtk.Actions` および `com.canonical.dbusmenu` からメニュー構造を収集する。

mod dbusmenu;
mod gtk_menus;
mod model;
mod registrar;

use crate::dbusmenu::DbusAppMenuState;
use crate::gtk_menus::{GtkMenuState, GtkWindowProps};
use crate::model::serialize_tree;
use crate::registrar::{AppMenuRegistrar, RegistrarState, REGISTRAR_BUS, REGISTRAR_PATH};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

const GLOBAL_MENU_BUS: &str = "space.unmade.GlobalMenu";
const GLOBAL_MENU_PATH: &str = "/space/unmade/GlobalMenu";

enum Command {
    WindowSwitched(HashMap<String, String>),
    ActivateMenuItem(String),
    RequestMenuTree,
    RetryInit { gen: u64 },
    GtkChangedSignal {
        sender: String,
        path: String,
        member: String,
        msg: zbus::Message,
    },
    DbusMenuSignal {
        sender: String,
        path: String,
        member: String,
        msg: zbus::Message,
    },
    DebouncedPush { gen: u64, force: bool, need_dbus_resync: bool },
    Shutdown,
}

struct GlobalMenuService {
    tx: mpsc::UnboundedSender<Command>,
}

#[zbus::interface(name = "space.unmade.GlobalMenu")]
impl GlobalMenuService {
    async fn window_switched(
        &self,
        #[zbus(signal_emitter)] ctx: SignalEmitter<'_>,
        window_data: HashMap<String, String>,
    ) {
        let _ = Self::window_switched_signal(&ctx, window_data.clone()).await;
        let _ = self.tx.send(Command::WindowSwitched(window_data));
    }

    async fn activate_menu_item(
        &self,
        #[zbus(signal_emitter)] ctx: SignalEmitter<'_>,
        item_path: String,
    ) {
        let _ = Self::activate_menu_item_signal(&ctx, item_path.clone()).await;
        let _ = self.tx.send(Command::ActivateMenuItem(item_path));
    }

    async fn request_menu_tree(&self, #[zbus(signal_emitter)] ctx: SignalEmitter<'_>) {
        let _ = Self::request_menu_tree_signal(&ctx).await;
        let _ = self.tx.send(Command::RequestMenuTree);
    }

    async fn echo_signal(
        &self,
        #[zbus(signal_emitter)] ctx: SignalEmitter<'_>,
        menu: &str,
        x: u32,
    ) {
        let _ = Self::menu_activated(&ctx, menu, x).await;
    }

    async fn echo_send_top_level_menus(
        &self,
        #[zbus(signal_emitter)] ctx: SignalEmitter<'_>,
        top_level_menus: Vec<String>,
    ) {
        let _ = Self::send_top_level_menus(&ctx, top_level_menus).await;
    }

    async fn echo_send_menu_tree(
        &self,
        #[zbus(signal_emitter)] ctx: SignalEmitter<'_>,
        tree_json: &str,
        request: &str,
    ) {
        let _ = Self::menu_tree_request(&ctx, request).await;
        let _ = Self::send_menu_tree(&ctx, tree_json).await;
    }

    async fn echo_menu_on_off(&self, #[zbus(signal_emitter)] ctx: SignalEmitter<'_>, on: bool) {
        let _ = Self::menu_on_off(&ctx, on).await;
    }

    async fn request_window_actions(&self, #[zbus(signal_emitter)] ctx: SignalEmitter<'_>) {
        let _ = Self::request_window_actions_signal(&ctx).await;
    }

    async fn list_window_actions(
        &self,
        #[zbus(signal_emitter)] ctx: SignalEmitter<'_>,
        action_list: Vec<String>,
    ) {
        let _ = Self::list_window_actions_signal(&ctx, action_list).await;
    }

    async fn activate_window_action(
        &self,
        #[zbus(signal_emitter)] ctx: SignalEmitter<'_>,
        action: &str,
    ) {
        let _ = Self::activate_window_action_signal(&ctx, action).await;
    }

    async fn emit_hud_activated(&self, #[zbus(signal_emitter)] ctx: SignalEmitter<'_>) {
        let _ = Self::hud_activated(&ctx).await;
    }

    #[zbus(signal)]
    async fn menu_activated(ctx: &SignalEmitter<'_>, menu: &str, x: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn window_switched_signal(
        ctx: &SignalEmitter<'_>,
        window_data: HashMap<String, String>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn menu_tree_request(ctx: &SignalEmitter<'_>, request: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn send_menu_tree(ctx: &SignalEmitter<'_>, tree_json: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn activate_menu_item_signal(
        ctx: &SignalEmitter<'_>,
        item_path: String,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn request_menu_tree_signal(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn send_top_level_menus(
        ctx: &SignalEmitter<'_>,
        top_level_menus: Vec<String>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn menu_on_off(ctx: &SignalEmitter<'_>, on: bool) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn request_window_actions_signal(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn list_window_actions_signal(
        ctx: &SignalEmitter<'_>,
        top_level_menus: Vec<String>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn activate_window_action_signal(
        ctx: &SignalEmitter<'_>,
        action: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn hud_activated(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct WindowSession {
    gen_id: u64,
    request_id: String,
    tries: u8,
    gtk: GtkMenuState,
    dbusmenu: DbusAppMenuState,
    sent_json: Option<String>,
    debounce_scheduled: bool,
}

impl WindowSession {
    fn from_window_data(gen_id: u64, data: &HashMap<String, String>) -> Self {
        let xid = data
            .get("xid")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let request_id = data.get("request").cloned().unwrap_or_default();
        let props = GtkWindowProps {
            bus_name: data.get("gtk_unique_bus_name").cloned().unwrap_or_default(),
            app_path: data
                .get("gtk_application_object_path")
                .cloned()
                .unwrap_or_default(),
            win_path: data
                .get("gtk_window_object_path")
                .cloned()
                .unwrap_or_default(),
            menubar_path: data
                .get("gtk_menubar_object_path")
                .cloned()
                .unwrap_or_default(),
            appmenu_path: data
                .get("gtk_app_menu_object_path")
                .cloned()
                .unwrap_or_default(),
        };
        Self {
            gen_id,
            request_id,
            tries: 0,
            gtk: GtkMenuState::new(props),
            dbusmenu: DbusAppMenuState::new(xid),
            sent_json: None,
            debounce_scheduled: false,
        }
    }

    async fn fetch_menus(
        &mut self,
        conn: &zbus::Connection,
        registrar: &Arc<Mutex<RegistrarState>>,
    ) {
        self.gtk.fetch(conn).await;
        if self.gtk.nodes.is_empty() {
            self.dbusmenu.resolve_and_fetch(conn, registrar).await;
        } else {
            self.dbusmenu.clear();
        }
    }

    fn current_top_level(&self) -> &[String] {
        if !self.gtk.top_level_menus.is_empty() {
            &self.gtk.top_level_menus
        } else {
            &self.dbusmenu.top_level_menus
        }
    }

    fn current_tree_json(&self) -> String {
        if !self.dbusmenu.nodes.is_empty() {
            serialize_tree(&self.dbusmenu.nodes)
        } else if !self.gtk.nodes.is_empty() {
            serialize_tree(&self.gtk.nodes)
        } else {
            "[]".to_string()
        }
    }

    fn is_empty(&self) -> bool {
        self.gtk.nodes.is_empty() && self.dbusmenu.nodes.is_empty()
    }
}

async fn emit_tree(
    conn: &zbus::Connection,
    session: &mut WindowSession,
    only_if_changed: bool,
) {
    let json = session.current_tree_json();
    if only_if_changed && session.sent_json.as_deref() == Some(json.as_str()) {
        return;
    }
    let iface_ref = match conn
        .object_server()
        .interface::<_, GlobalMenuService>(GLOBAL_MENU_PATH)
        .await
    {
        Ok(r) => r,
        Err(_) => return,
    };
    let emitter = iface_ref.signal_emitter();
    if GlobalMenuService::menu_tree_request(emitter, &session.request_id)
        .await
        .is_ok()
        && GlobalMenuService::send_menu_tree(emitter, &json)
            .await
            .is_ok()
    {
        session.sent_json = Some(json);
    }
}

async fn emit_top_level(conn: &zbus::Connection, top_level: &[String]) {
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, GlobalMenuService>(GLOBAL_MENU_PATH)
        .await
    {
        let _ = GlobalMenuService::send_top_level_menus(
            iface_ref.signal_emitter(),
            top_level.to_vec(),
        )
        .await;
    }
}

async fn setup_signal_matches(conn: &zbus::Connection) {
    let Ok(dbus_proxy) = zbus::fdo::DBusProxy::new(conn).await else {
        return;
    };
    for (iface, member) in [
        ("org.gtk.Menus", "Changed"),
        ("org.gtk.Actions", "Changed"),
        ("com.canonical.dbusmenu", "ItemsPropertiesUpdated"),
        ("com.canonical.dbusmenu", "LayoutUpdated"),
    ] {
        if let Ok(rule) = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(iface)
            .and_then(|b| b.member(member))
            .map(|b| b.build())
        {
            let _ = dbus_proxy.add_match_rule(rule).await;
        }
    }
}

fn gtk_prefix_for_path(props: &GtkWindowProps, path: &str) -> Option<&'static str> {
    if !props.app_path.is_empty() && path == props.app_path {
        Some("app.")
    } else if !props.win_path.is_empty() && path == props.win_path {
        Some("win.")
    } else if !props.menubar_path.is_empty() && path == props.menubar_path {
        Some("unity.")
    } else {
        None
    }
}

async fn coordinator_loop(
    conn: zbus::Connection,
    registrar: Arc<Mutex<RegistrarState>>,
    mut rx: mpsc::UnboundedReceiver<Command>,
    tx: mpsc::UnboundedSender<Command>,
) {
    let mut gen_seq: u64 = 1;
    let mut current = WindowSession::from_window_data(gen_seq, &HashMap::new());

    while let Some(cmd) = rx.recv().await {
        match cmd {
            Command::Shutdown => break,
            Command::WindowSwitched(data) => {
                current.gtk.close(&conn).await;
                gen_seq += 1;
                current = WindowSession::from_window_data(gen_seq, &data);
                current.fetch_menus(&conn, &registrar).await;
                emit_top_level(&conn, current.current_top_level()).await;
                emit_tree(&conn, &mut current, false).await;

                if current.is_empty() && current.tries < 2 {
                    current.tries += 1;
                    let retry_tx = tx.clone();
                    let retry_gen = current.gen_id;
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        let _ = retry_tx.send(Command::RetryInit { gen: retry_gen });
                    });
                }
            }
            Command::RetryInit { gen } => {
                if gen != current.gen_id || !current.is_empty() {
                    continue;
                }
                current.fetch_menus(&conn, &registrar).await;
                if !current.is_empty() {
                    emit_top_level(&conn, current.current_top_level()).await;
                    emit_tree(&conn, &mut current, false).await;
                } else if current.tries < 2 {
                    current.tries += 1;
                    let retry_tx = tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        let _ = retry_tx.send(Command::RetryInit { gen });
                    });
                }
            }
            Command::RequestMenuTree => {
                emit_tree(&conn, &mut current, false).await;
            }
            Command::ActivateMenuItem(item_path) => {
                let mut activated = current.gtk.activate(&conn, &item_path).await;
                if !activated {
                    activated = current.dbusmenu.activate(&conn, &item_path).await;
                }
                if activated {
                    let post_tx = tx.clone();
                    let post_gen = current.gen_id;
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let _ = post_tx.send(Command::DebouncedPush {
                            gen: post_gen,
                            force: true,
                            need_dbus_resync: false,
                        });
                    });
                }
            }
            Command::GtkChangedSignal {
                sender,
                path,
                member,
                msg,
            } => {
                if current.gtk.props.bus_name.is_empty() || sender != current.gtk.props.bus_name {
                    continue;
                }
                let mut touched = false;
                if member == "Changed" {
                    let body = msg.body();
                    if let Ok(changes) = body
                        .deserialize::<Vec<(u32, u32, u32, u32, Vec<HashMap<String, OwnedValue>>)>>()
                    {
                        if current.gtk.apply_menus_changed(&path, changes) {
                            let _ = current.gtk.sync_groups(&conn, &path).await;
                            current.gtk.rebuild_tree();
                            touched = true;
                        }
                    } else if let Some(prefix) = gtk_prefix_for_path(&current.gtk.props, &path) {
                        if let Ok((removed, enabled_ch, state_ch, added)) = body.deserialize::<(
                            Vec<String>,
                            HashMap<String, bool>,
                            HashMap<String, OwnedValue>,
                            HashMap<String, (bool, String, Vec<OwnedValue>)>,
                        )>() {
                            if current.gtk.apply_actions_changed(
                                prefix, removed, enabled_ch, state_ch, added,
                            ) {
                                touched = true;
                            }
                        }
                    }
                }
                if touched && !current.debounce_scheduled {
                    current.debounce_scheduled = true;
                    let push_tx = tx.clone();
                    let push_gen = current.gen_id;
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        let _ = push_tx.send(Command::DebouncedPush {
                            gen: push_gen,
                            force: false,
                            need_dbus_resync: false,
                        });
                    });
                }
            }
            Command::DbusMenuSignal {
                sender,
                path,
                member,
                msg,
            } => {
                if current.dbusmenu.service_name.is_empty()
                    || sender != current.dbusmenu.service_name
                    || path != current.dbusmenu.object_path
                {
                    continue;
                }
                let mut need_resync = false;
                let mut touched = false;
                if member == "LayoutUpdated" {
                    need_resync = true;
                    touched = true;
                } else if member == "ItemsPropertiesUpdated" {
                    if let Ok((updated, _removed)) = msg.body().deserialize::<(
                        Vec<(i32, HashMap<String, OwnedValue>)>,
                        Vec<(i32, Vec<String>)>,
                    )>() {
                        let (in_place, resync) = current.dbusmenu.apply_properties_updated(updated);
                        touched = in_place || resync;
                        need_resync = resync;
                    }
                }
                if touched && !current.debounce_scheduled {
                    current.debounce_scheduled = true;
                    let push_tx = tx.clone();
                    let push_gen = current.gen_id;
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        let _ = push_tx.send(Command::DebouncedPush {
                            gen: push_gen,
                            force: false,
                            need_dbus_resync: need_resync,
                        });
                    });
                }
            }
            Command::DebouncedPush {
                gen,
                force,
                need_dbus_resync,
            } => {
                if gen != current.gen_id {
                    continue;
                }
                current.debounce_scheduled = false;
                if need_dbus_resync {
                    current.dbusmenu.fetch_layout(&conn).await;
                }
                emit_tree(&conn, &mut current, !force).await;
            }
        }
    }

    current.gtk.close(&conn).await;
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("global-menu: セッション D-Bus に接続できませんでした: {e}");
            return ExitCode::from(1);
        }
    };

    // すでに別の global-menu が稼働していれば起動しない (service.py と同等)
    if let Ok(dbus_proxy) = zbus::fdo::DBusProxy::new(&conn).await {
        if dbus_proxy
            .name_has_owner(GLOBAL_MENU_BUS.try_into().unwrap())
            .await
            .unwrap_or(false)
        {
            return ExitCode::SUCCESS;
        }
    }

    let registrar_state = Arc::new(Mutex::new(RegistrarState::default()));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (quit_tx, mut quit_rx) = mpsc::unbounded_channel();

    let registrar_iface = AppMenuRegistrar {
        state: Arc::clone(&registrar_state),
        shutdown_tx: quit_tx.clone(),
    };
    if let Err(e) = conn.object_server().at(REGISTRAR_PATH, registrar_iface).await {
        eprintln!("global-menu: Registrar オブジェクト登録に失敗しました: {e}");
        return ExitCode::from(1);
    }

    let menu_service = GlobalMenuService { tx: cmd_tx.clone() };
    if let Err(e) = conn
        .object_server()
        .at(GLOBAL_MENU_PATH, menu_service)
        .await
    {
        eprintln!("global-menu: GlobalMenu オブジェクト登録に失敗しました: {e}");
        return ExitCode::from(1);
    }

    // 既存の Registrar がなければ com.canonical.AppMenu.Registrar も引き受ける
    let _ = conn.request_name(REGISTRAR_BUS).await;
    if let Err(e) = conn.request_name(GLOBAL_MENU_BUS).await {
        eprintln!("global-menu: バス名 {GLOBAL_MENU_BUS} の取得に失敗しました: {e}");
        return ExitCode::from(1);
    }

    setup_signal_matches(&conn).await;

    // Registrar 登録主の消滅監視 + org.gtk.* / com.canonical.dbusmenu シグナル配送
    let sig_conn = conn.clone();
    let sig_reg = Arc::clone(&registrar_state);
    let sig_tx = cmd_tx.clone();
    tokio::spawn(async move {
        let dbus_proxy = zbus::fdo::DBusProxy::new(&sig_conn).await.ok();
        let mut owner_stream = match &dbus_proxy {
            Some(p) => p.receive_name_owner_changed().await.ok(),
            None => None,
        };
        let mut msg_stream = zbus::MessageStream::from(&sig_conn);

        loop {
            tokio::select! {
                Some(sig) = async {
                    match &mut owner_stream {
                        Some(s) => s.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Ok(args) = sig.args() {
                        if args.new_owner.is_none() {
                            sig_reg.lock().unwrap().remove_sender(args.name.as_str());
                        }
                    }
                }
                Some(Ok(msg)) = msg_stream.next() => {
                    let hdr = msg.header();
                    if hdr.message_type() != zbus::message::Type::Signal {
                        continue;
                    }
                    let Some(iface) = hdr.interface().map(|i| i.as_str().to_string()) else {
                        continue;
                    };
                    let Some(member) = hdr.member().map(|m| m.as_str().to_string()) else {
                        continue;
                    };
                    let sender = hdr.sender().map(|s| s.as_str().to_string()).unwrap_or_default();
                    let path = hdr.path().map(|p| p.as_str().to_string()).unwrap_or_default();
                    if iface == "org.gtk.Menus" || iface == "org.gtk.Actions" {
                        let _ = sig_tx.send(Command::GtkChangedSignal { sender, path, member, msg });
                    } else if iface == "com.canonical.dbusmenu" {
                        let _ = sig_tx.send(Command::DbusMenuSignal { sender, path, member, msg });
                    }
                }
                else => break,
            }
        }
    });

    let actor_conn = conn.clone();
    let actor_reg = Arc::clone(&registrar_state);
    let actor_tx = cmd_tx.clone();
    let actor_handle = tokio::spawn(async move {
        coordinator_loop(actor_conn, actor_reg, cmd_rx, actor_tx).await;
    });

    // SIGTERM / SIGINT / Registrar::Q でクリーン終了
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("sigterm handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = quit_rx.recv() => {}
        }
    }
    let _ = cmd_tx.send(Command::Shutdown);
    let _ = actor_handle.await;
    ExitCode::SUCCESS
}
