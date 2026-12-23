//! Pure-Rust D-Bus client connecting `ringo-shell-ui` top bar to the
//! `space.unmade.GlobalMenu` daemon (`apps/services-rs/crates/global-menu-daemon`)
//! plus a clickable macOS bold active-application menu.

use gtk::prelude::*;
use ringo_ipc::{CompositorCommand, WindowSnapshot};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use crate::ipc_client::IpcClient;
use crate::sysinfo;

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum GlobalMenuNode {
    Separator {
        #[allow(dead_code)]
        separator: bool,
    },
    Item {
        label: String,
        key: String,
        #[serde(default = "default_true")]
        enabled: bool,
        #[serde(rename = "toggleType", default)]
        toggle_type: String,
        #[serde(rename = "toggleState", default)]
        toggle_state: bool,
        #[serde(default)]
        accel: Option<String>,
        #[serde(default)]
        children: Vec<GlobalMenuNode>,
    },
}

fn default_true() -> bool {
    true
}

static MENU_TREE_STORE: LazyLock<Mutex<Vec<GlobalMenuNode>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static MENU_TREE_REV: AtomicU64 = AtomicU64::new(0);
static LISTENER_STARTED: AtomicBool = AtomicBool::new(false);

fn ensure_global_menu_listener() {
    if LISTENER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            let Some(conn) = sysinfo::session_connection().await else {
                return;
            };
            if let Ok(dbus_proxy) = zbus::fdo::DBusProxy::new(&conn).await {
                if let Ok(rule) = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface("space.unmade.GlobalMenu")
                {
                    let _ = dbus_proxy.add_match_rule(rule.build()).await;
                }
            }
            let mut stream = zbus::MessageStream::from(&conn);
            while let Some(Ok(msg)) = sysinfo::next_dbus_message(&mut stream).await {
                let hdr = msg.header();
                if hdr.interface().map(|i| i.as_str()) != Some("space.unmade.GlobalMenu") {
                    continue;
                }
                if hdr.member().map(|m| m.as_str()) == Some("SendMenuTree") {
                    if let Ok(tree_json) = msg.body().deserialize::<String>() {
                        let parsed = serde_json::from_str::<Vec<GlobalMenuNode>>(&tree_json)
                            .unwrap_or_default();
                        if let Ok(mut guard) = MENU_TREE_STORE.lock() {
                            *guard = parsed;
                            MENU_TREE_REV.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        });
    }
}

pub struct GlobalMenuBar {
    pub container: gtk::Box,
    app_btn: gtk::MenuButton,
    app_label: gtk::Label,
    menus_box: gtk::Box,
    ipc: IpcClient,
    last_window_key: RefCell<Option<(u64, String, Option<String>)>>,
    focused_info: Rc<RefCell<Option<(u64, String, String)>>>,
    menu_popovers: Rc<RefCell<Vec<gtk::Popover>>>,
}

impl GlobalMenuBar {
    pub fn new(ipc: IpcClient) -> Self {
        ensure_global_menu_listener();

        let container = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        container.set_valign(gtk::Align::Center);

        let app_btn = gtk::MenuButton::new();
        app_btn.set_has_frame(false);
        let app_label = gtk::Label::new(Some("Files(RS)"));
        app_label.add_css_class("ringo-app-title");
        app_btn.set_child(Some(&app_label));

        let focused_info: Rc<RefCell<Option<(u64, String, String)>>> = Rc::new(RefCell::new(None));
        let app_pop = gtk::Popover::new();
        app_pop.add_css_class("ringo-menu-popover");
        app_pop.set_has_arrow(false);
        app_btn.set_popover(Some(&app_pop));

        // Rebuild the active-app popover on open so actions always match the focused window.
        let fi_open = Rc::clone(&focused_info);
        let ipc_open = ipc.clone();
        app_pop.connect_show(move |pop| {
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 1);
            vbox.set_size_request(210, -1);
            let add_row = |label: &str, shortcut: Option<&str>, f: Box<dyn Fn()>| {
                let b = gtk::Button::new();
                b.add_css_class("ringo-menu-item");
                b.set_has_frame(false);
                b.set_halign(gtk::Align::Fill);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let l = gtk::Label::new(Some(label));
                l.set_xalign(0.0);
                l.set_hexpand(true);
                row.append(&l);
                if let Some(sc) = shortcut {
                    let sl = gtk::Label::new(Some(sc));
                    sl.add_css_class("ringo-menu-shortcut");
                    row.append(&sl);
                }
                b.set_child(Some(&row));
                let p = pop.clone();
                b.connect_clicked(move |_| {
                    p.popdown();
                    f();
                });
                vbox.append(&b);
            };
            let add_sep = || {
                let s = gtk::Separator::new(gtk::Orientation::Horizontal);
                s.add_css_class("ringo-menu-sep");
                vbox.append(&s);
            };

            if let Some((wid, app_id, display_name)) = fi_open.borrow().clone() {
                let ipc_m = ipc_open.clone();
                add_row("ウィンドウを最小化", Some("⌘M"), Box::new(move || {
                    ipc_m.send(CompositorCommand::MinimizeWindow(wid));
                }));
                let ipc_c = ipc_open.clone();
                add_row("ウィンドウを閉じる", Some("⌘W"), Box::new(move || {
                    ipc_c.send(CompositorCommand::CloseWindow(wid));
                }));
                add_sep();
                let ipc_q = ipc_open.clone();
                let quit_lbl = format!("{display_name} を終了");
                add_row(&quit_lbl, Some("⌘Q"), Box::new(move || {
                    if !app_id.is_empty() {
                        ipc_q.send(CompositorCommand::QuitApp(app_id.clone()));
                    } else {
                        ipc_q.send(CompositorCommand::CloseWindow(wid));
                    }
                }));
            } else {
                add_row("Files(RS) を開く", None, Box::new(|| {
                    sysinfo::spawn_detached_app("files-rs", &[]);
                }));
                add_row("設定…", Some("⌘,"), Box::new(|| {
                    sysinfo::spawn_detached_app("nixos-system-settings", &[]);
                }));
            }
            pop.set_child(Some(&vbox));
        });

        let menus_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        container.append(&app_btn);
        container.append(&menus_box);

        let menu_popovers: Rc<RefCell<Vec<gtk::Popover>>> = Rc::new(RefCell::new(Vec::new()));
        let weak_menus = menus_box.downgrade();
        let pops_ref = Rc::clone(&menu_popovers);
        let mut last_rev = u64::MAX;
        glib::timeout_add_local(std::time::Duration::from_millis(350), move || {
            let Some(mbox) = weak_menus.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let rev = MENU_TREE_REV.load(Ordering::Relaxed);
            if rev != last_rev {
                last_rev = rev;
                let tree = MENU_TREE_STORE
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();
                rebuild_top_level_menus(&mbox, &pops_ref, &tree);
            }
            glib::ControlFlow::Continue
        });

        Self {
            container,
            app_btn,
            app_label,
            menus_box,
            ipc,
            last_window_key: RefCell::new(None),
            focused_info,
            menu_popovers,
        }
    }

    pub fn update_focused(&self, focused: Option<&WindowSnapshot>) {
        let _ = (&self.app_btn, &self.menus_box, &self.ipc);
        let display_name = focused
            .map(resolve_app_display_name)
            .unwrap_or_else(|| "Files(RS)".to_string());
        if self.app_label.text().as_str() != display_name {
            self.app_label.set_text(&display_name);
        }

        let next_info = focused.map(|w| (w.id, w.app_id.clone(), display_name.clone()));
        *self.focused_info.borrow_mut() = next_info;

        let new_key = focused.map(|w| {
            (
                w.id,
                w.app_id.clone(),
                w.gtk_menubar_object_path.clone(),
            )
        });
        if *self.last_window_key.borrow() == new_key {
            return;
        }
        *self.last_window_key.borrow_mut() = new_key;

        // Deduplicated pure-Rust D-Bus notification to `space.unmade.GlobalMenu` (no gdbus spawn!).
        let mut payload: HashMap<String, String> = HashMap::new();
        if let Some(w) = focused {
            if let Some(bus) = w.gtk_unique_bus_name.as_deref() {
                payload.insert("unique_bus_name".into(), bus.into());
            }
            if let Some(menubar) = w.gtk_menubar_object_path.as_deref() {
                payload.insert("menubar_object_path".into(), menubar.into());
            }
            if let Some(app_id) = w.gtk_application_id.as_deref() {
                payload.insert("application_id".into(), app_id.into());
            }
            if let Some(app_menu) = w.gtk_app_menu_object_path.as_deref() {
                payload.insert("app_menu_object_path".into(), app_menu.into());
            }
            if let Some(win_path) = w.gtk_window_object_path.as_deref() {
                payload.insert("window_object_path".into(), win_path.into());
            }
            if !w.app_id.is_empty() {
                payload.insert("wm_class".into(), w.app_id.clone());
            }
        }

        if payload.contains_key("unique_bus_name") && payload.contains_key("menubar_object_path") {
            if let Some(rt) = sysinfo::runtime() {
                rt.spawn(async move {
                    let Some(conn) = sysinfo::session_connection().await else {
                        return;
                    };
                    if let Ok(proxy) = zbus::Proxy::new(
                        &conn,
                        "space.unmade.GlobalMenu",
                        "/space/unmade/GlobalMenu",
                        "space.unmade.GlobalMenu",
                    )
                    .await
                    {
                        let _: Result<(), _> = proxy.call("WindowSwitched", &(payload,)).await;
                        let _: Result<(), _> = proxy.call("RequestMenuTree", &()).await;
                    }
                });
            }
        } else if let Ok(mut guard) = MENU_TREE_STORE.lock() {
            if !guard.is_empty() {
                guard.clear();
                MENU_TREE_REV.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for GlobalMenuBar {
    fn drop(&mut self) {
        for pop in self.menu_popovers.borrow_mut().drain(..) {
            pop.unparent();
        }
    }
}

fn resolve_app_display_name(w: &WindowSnapshot) -> String {
    crate::app_resolver::resolve_window_display_name(w)
}

fn rebuild_top_level_menus(
    menus_box: &gtk::Box,
    popovers: &Rc<RefCell<Vec<gtk::Popover>>>,
    tree: &[GlobalMenuNode],
) {
    for pop in popovers.borrow_mut().drain(..) {
        pop.unparent();
    }
    while let Some(c) = menus_box.first_child() {
        menus_box.remove(&c);
    }

    for node in tree.iter().take(10) {
        let GlobalMenuNode::Item {
            label,
            key,
            enabled,
            children,
            ..
        } = node
        else {
            continue;
        };
        let clean = crate::tray::strip_dbusmenu_mnemonic(label);
        if clean.is_empty() {
            continue;
        }
        if children.is_empty() {
            let btn = gtk::Button::with_label(&clean);
            btn.set_has_frame(false);
            btn.set_sensitive(*enabled);
            let k = key.clone();
            btn.connect_clicked(move |_| activate_global_menu_item(k.clone()));
            menus_box.append(&btn);
        } else {
            let mb = gtk::MenuButton::new();
            mb.set_has_frame(false);
            mb.set_label(&clean);
            mb.set_sensitive(*enabled);
            let pop = gtk::Popover::new();
            pop.add_css_class("ringo-menu-popover");
            pop.set_has_arrow(false);
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 1);
            vbox.set_size_request(210, -1);
            append_global_menu_children(&vbox, children, &pop, 0);
            pop.set_child(Some(&vbox));
            mb.set_popover(Some(&pop));
            menus_box.append(&mb);
        }
    }
}

fn append_global_menu_children(
    vbox: &gtk::Box,
    nodes: &[GlobalMenuNode],
    pop: &gtk::Popover,
    depth: usize,
) {
    for node in nodes {
        match node {
            GlobalMenuNode::Separator { .. } => {
                let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                sep.add_css_class("ringo-menu-sep");
                vbox.append(&sep);
            }
            GlobalMenuNode::Item {
                label,
                key,
                enabled,
                toggle_type,
                toggle_state,
                accel,
                children,
            } => {
                let clean = crate::tray::strip_dbusmenu_mnemonic(label);
                if !children.is_empty() {
                    let hdr = gtk::Label::new(Some(&clean));
                    hdr.add_css_class("ringo-muted");
                    hdr.set_xalign(0.0);
                    hdr.set_margin_start(10);
                    hdr.set_margin_top(4);
                    vbox.append(&hdr);
                    append_global_menu_children(vbox, children, pop, depth + 1);
                    continue;
                }
                let prefix = match (toggle_type.as_str(), *toggle_state) {
                    ("checkmark", true) => "✓ ",
                    ("radio", true) => "● ",
                    _ => "",
                };
                let indent = "  ".repeat(depth.min(2));
                let display = format!("{indent}{prefix}{clean}");
                let btn = gtk::Button::new();
                btn.add_css_class("ringo-menu-item");
                btn.set_has_frame(false);
                btn.set_halign(gtk::Align::Fill);
                btn.set_sensitive(*enabled);
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let lbl = gtk::Label::new(Some(&display));
                lbl.set_xalign(0.0);
                lbl.set_hexpand(true);
                row.append(&lbl);
                if let Some(ac) = accel.as_deref().filter(|s| !s.is_empty()) {
                    let al = gtk::Label::new(Some(ac));
                    al.add_css_class("ringo-menu-shortcut");
                    row.append(&al);
                }
                btn.set_child(Some(&row));
                let p = pop.clone();
                let k = key.clone();
                btn.connect_clicked(move |_| {
                    p.popdown();
                    activate_global_menu_item(k.clone());
                });
                vbox.append(&btn);
            }
        }
    }
}

fn activate_global_menu_item(key: String) {
    if let Some(rt) = sysinfo::runtime() {
        rt.spawn(async move {
            let Some(conn) = sysinfo::session_connection().await else {
                return;
            };
            if let Ok(proxy) = zbus::Proxy::new(
                &conn,
                "space.unmade.GlobalMenu",
                "/space/unmade/GlobalMenu",
                "space.unmade.GlobalMenu",
            )
            .await
            {
                let _: Result<(), _> = proxy.call("ActivateMenuItem", &(key,)).await;
            }
        });
    }
}
