//! AirDrop — KDE Connect と LocalSend による近くの端末との共有 (Rust 版)。

mod core;
mod glass;
mod kdeconnect;
mod localsend;

use crate::core::{
    accept_state, describe_rejections, path_to_uri, payload_from_arguments, ready_device,
    sendable_devices, sent_message, sort_devices, split_sendable, Device, Payload, PayloadKind,
};
use crate::glass::GlassStyle;
use crate::kdeconnect::{
    fake_mode_from_env, DaemonState, DaemonStatus, KdeConnectClient, DAEMON_MISSING_MESSAGE,
};
use crate::localsend::{LocalSendClient, LocalSendEvent, ReceiveRequest};
use adw::prelude::*;
use gtk::gdk;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

const APP_ID: &str = "org.nixos.AirDrop";
const APP_NAME: &str = "AirDrop";
const KDECONNECT_APP_ID: &str = "org.kde.kdeconnect.app.desktop";
const STYLE_CSS: &str = include_str!("style.css");

const HINT_TEXT: &str = "ファイルを端末のアイコンへドロップすると送信します";
const EMPTY_TITLE: &str = "近くの端末が見つかりません";
const EMPTY_NO_DEVICES: &str =
    "同じネットワークの端末で LocalSend を開くか、\nKDE Connect でこのコンピュータとペアリングしてください。";
const EMPTY_NO_DAEMON: &str =
    "KDE Connect (kdeconnectd) が動いていません。\n「再試行」を押すと起動を試みます。";
const EMPTY_DAEMON_ERROR: &str = "KDE Connect (kdeconnectd) に接続できません。";

const STYLE_PRIORITY: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
const GLASS_PRIORITY: u32 = STYLE_PRIORITY + 2;
const GLASS_SELECTORS: &[&str] = &["window.airdrop-window"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (26, 28, 36);

fn payload_icons(kind: &PayloadKind) -> &'static [&'static str] {
    match kind {
        PayloadKind::Files => &[
            "document-send-symbolic",
            "mail-attachment-symbolic",
            "text-x-generic-symbolic",
        ],
        PayloadKind::Link => &["insert-link-symbolic", "text-x-generic-symbolic"],
        PayloadKind::Text => &["edit-paste-symbolic", "text-x-generic-symbolic"],
    }
}

fn file_to_uri(file: &gio::File) -> String {
    if let Some(path) = file.path() {
        path_to_uri(&path, None)
    } else {
        file.uri().to_string()
    }
}

fn state_dir_default() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("airdrop/localsend");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".local/state/airdrop/localsend")
}

fn download_dir_default() -> PathBuf {
    let base = glib::user_special_dir(glib::UserDirectory::Downloads).unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(home).join("Downloads")
    });
    base.join("AirDrop")
}

struct DeviceTile {
    button: gtk::Button,
    icon: gtk::Image,
    name_label: gtk::Label,
    status_label: gtk::Label,
    battery_icon: gtk::Image,
    battery_label: gtk::Label,
    device: Rc<RefCell<Device>>,
}

impl DeviceTile {
    fn new(ctx: &Rc<RefCell<AppContext>>, device: Device) -> Self {
        let button = gtk::Button::new();
        button.add_css_class("flat");
        button.add_css_class("airdrop-device");
        button.set_valign(gtk::Align::Start);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 7);

        let avatar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        avatar.add_css_class("airdrop-avatar");
        avatar.set_halign(gtk::Align::Center);
        let icon = gtk::Image::builder()
            .pixel_size(44)
            .hexpand(true)
            .vexpand(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        icon.add_css_class("airdrop-avatar-icon");
        avatar.append(&icon);
        column.append(&avatar);

        let name_label = gtk::Label::new(None);
        name_label.set_ellipsize(pango::EllipsizeMode::End);
        name_label.set_max_width_chars(14);
        name_label.set_justify(gtk::Justification::Center);
        name_label.add_css_class("airdrop-device-name");
        column.append(&name_label);

        let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        status_row.set_halign(gtk::Align::Center);
        let status_label = gtk::Label::new(None);
        status_label.add_css_class("airdrop-device-status");
        status_row.append(&status_label);

        let battery_icon = gtk::Image::builder().pixel_size(14).margin_start(4).build();
        battery_icon.add_css_class("airdrop-battery-icon");
        status_row.append(&battery_icon);

        let battery_label = gtk::Label::new(None);
        battery_label.add_css_class("airdrop-device-status");
        status_row.append(&battery_label);
        column.append(&status_row);

        button.set_child(Some(&column));

        let dev_rc = Rc::new(RefCell::new(device.clone()));
        {
            let ctx_c = Rc::clone(ctx);
            let dev_c = Rc::clone(&dev_rc);
            button.connect_clicked(move |_| {
                let d = dev_c.borrow().clone();
                AppContext::tile_clicked(&ctx_c, d);
            });
        }

        let drop_target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
        drop_target.set_types(&[gdk::FileList::static_type(), String::static_type()]);
        {
            let ctx_c = Rc::clone(ctx);
            let dev_c = Rc::clone(&dev_rc);
            drop_target.connect_accept(move |_, drop| {
                let d = dev_c.borrow();
                if !d.can_send() || ctx_c.borrow().sending.contains(&d.id) {
                    return false;
                }
                let formats = drop.formats();
                formats.contains_type(gdk::FileList::static_type())
                    || formats.contains_type(String::static_type())
            });
        }
        {
            let ctx_c = Rc::clone(ctx);
            let dev_c = Rc::clone(&dev_rc);
            drop_target.connect_drop(move |_, value, _, _| {
                let d = dev_c.borrow().clone();
                if let Ok(file_list) = value.get::<gdk::FileList>() {
                    let uris: Vec<String> =
                        file_list.files().iter().map(file_to_uri).collect();
                    if uris.is_empty() {
                        return false;
                    }
                    AppContext::send(&ctx_c, d, Payload::files(uris), false);
                    return true;
                }
                if let Ok(text) = value.get::<String>() {
                    if !text.trim().is_empty() {
                        AppContext::send(&ctx_c, d, Payload::from_text(&text), false);
                        return true;
                    }
                }
                false
            });
        }
        button.add_controller(drop_target);

        let tile = Self {
            button,
            icon,
            name_label,
            status_label,
            battery_icon,
            battery_label,
            device: dev_rc,
        };
        tile.update(&device, false, false, false);
        tile
    }

    fn update(&self, device: &Device, ready: bool, pending: bool, is_sending: bool) {
        *self.device.borrow_mut() = device.clone();
        self.name_label.set_label(&device.name);
        let gicon = gio::ThemedIcon::from_names(device.icon_names());
        self.icon.set_from_gicon(&gicon);
        let local = device.id.starts_with("localsend:");
        self.status_label
            .set_label(if local { "LocalSend" } else { device.status_text() });

        if let Some(bicon) = device.battery_icon_name() {
            self.battery_icon.set_visible(true);
            self.battery_icon.set_icon_name(Some(&bicon));
        } else {
            self.battery_icon.set_visible(false);
        }
        let btext = device.battery_text();
        self.battery_label.set_visible(!btext.is_empty());
        self.battery_label.set_label(&btext);

        let classes = [
            ("sendable", device.can_send()),
            ("offline", !device.reachable),
            ("unpaired", device.reachable && !device.paired),
            ("share-off", device.reachable && device.paired && !device.share_enabled),
            ("ready", ready && device.can_send()),
            ("sending", is_sending),
        ];
        for (cls, on) in classes {
            if on {
                self.button.add_css_class(cls);
            } else {
                self.button.remove_css_class(cls);
            }
        }
        self.button.set_sensitive(device.reachable && !is_sending);

        let mut tooltip = format!(
            "{} · {}",
            if local { "LocalSend" } else { "KDE Connect" },
            device.tooltip()
        );
        if device.can_send() {
            tooltip.push_str(if pending {
                "\nクリックで送信"
            } else {
                "\nクリックでファイルを選んで送信"
            });
        } else if device.reachable && !device.paired {
            if device.pair_requested_by_peer {
                tooltip.push_str("\nクリックでペア設定を承認");
            } else {
                tooltip.push_str("\nクリックでペア設定をリクエスト");
            }
            if !device.verification_key.is_empty() {
                tooltip.push_str(&format!("\n確認キー: {}", device.verification_key));
            }
        }
        self.button.set_tooltip_text(Some(&tooltip));
    }
}

struct WindowUi {
    window: adw::ApplicationWindow,
    window_title: adw::WindowTitle,
    pending_revealer: gtk::Revealer,
    pending_icon: gtk::Image,
    pending_heading: gtk::Label,
    pending_label: gtk::Label,
    pending_hint: gtk::Label,
    stack: gtk::Stack,
    wrap: adw::WrapBox,
    empty_page: adw::StatusPage,
    toast_overlay: adw::ToastOverlay,
    accept_row: gtk::Box,
    accept_group: adw::ToggleGroup,
    accept_note: gtk::Label,
    local_switch: gtk::Switch,
    local_status: gtk::Label,
    tiles: HashMap<String, DeviceTile>,
    updating_toggle: bool,
    focused_ready: Option<String>,
}

struct PendingShare {
    device_name: String,
    payload: Payload,
    note: String,
    from_pending: bool,
    original_pending: Option<Payload>,
}

struct AppContext {
    app: adw::Application,
    window: Option<WindowUi>,
    _glass: Option<GlassStyle>,
    preview: bool,
    shutting_down: bool,
    background: bool,
    hold_guard: Option<gio::ApplicationHoldGuard>,
    local_starting: bool,
    local_devices: Vec<Device>,
    local_transfer_status: String,
    receive_dialog: Option<adw::AlertDialog>,
    client: KdeConnectClient,
    localsend: LocalSendClient,
    devices: Vec<Device>,
    pending: Option<Payload>,
    sending: HashSet<String>,
    pending_local_shares: HashMap<String, PendingShare>,
    direct_callbacks: HashMap<u64, Box<dyn FnOnce(bool, String)>>,
    next_direct_id: u64,
}

impl AppContext {
    fn combined_state(&self) -> DaemonState {
        let kde = self.client.state();
        let mut all = kde.devices.clone();
        all.extend(self.local_devices.clone());
        let devices = sort_devices(all);
        let status = if !devices.is_empty() || self.localsend.is_running() {
            DaemonStatus::Ready
        } else {
            kde.status
        };
        DaemonState {
            status,
            devices,
            message: kde.message,
        }
    }

    fn apply_state(ctx: &Rc<RefCell<Self>>) {
        let state = ctx.borrow().combined_state();
        {
            let mut c = ctx.borrow_mut();
            if c.shutting_down {
                return;
            }
            c.devices = state.devices.clone();
        }
        let has_window = ctx.borrow().window.is_some();
        if !has_window {
            return;
        }

        // タイトル・スタック更新
        {
            let mut c = ctx.borrow_mut();
            let Some(win) = c.window.as_mut() else {
                return;
            };
            match state.status {
                DaemonStatus::Loading => {
                    win.stack.set_visible_child_name("loading");
                    win.window_title.set_subtitle("");
                }
                DaemonStatus::Unavailable => {
                    win.empty_page
                        .set_icon_name(Some("network-wireless-disabled-symbolic"));
                    let desc = if !state.message.is_empty()
                        && state.message != DAEMON_MISSING_MESSAGE
                    {
                        format!("{EMPTY_DAEMON_ERROR}\n{}", state.message)
                    } else {
                        EMPTY_NO_DAEMON.to_string()
                    };
                    win.empty_page.set_description(Some(&desc));
                    win.stack.set_visible_child_name("empty");
                    win.window_title
                        .set_subtitle("KDE Connect に接続できません");
                }
                DaemonStatus::Ready if state.devices.is_empty() => {
                    win.empty_page.set_icon_name(Some("phone-symbolic"));
                    win.empty_page.set_description(Some(EMPTY_NO_DEVICES));
                    win.stack.set_visible_child_name("empty");
                    win.window_title.set_subtitle("");
                }
                DaemonStatus::Ready => {
                    win.stack.set_visible_child_name("devices");
                    let count = sendable_devices(&state.devices).len();
                    let sub = if count > 0 {
                        format!("{count} 台に送信できます")
                    } else {
                        "送信できる端末がありません".to_string()
                    };
                    win.window_title.set_subtitle(&sub);
                }
            }
        }

        if state.status == DaemonStatus::Ready && !state.devices.is_empty() {
            Self::sync_tiles(ctx);
        }
        Self::sync_accept(ctx);
        Self::update_local_status(ctx);
    }

    fn sync_tiles(ctx: &Rc<RefCell<Self>>) {
        let (devices, pending, sending) = {
            let c = ctx.borrow();
            (c.devices.clone(), c.pending.clone(), c.sending.clone())
        };
        let ready_id = ready_device(&devices, pending.as_ref()).map(|d| d.id.clone());

        // 新規タイル作成（ctx の borrow_mut を保持したまま DeviceTile::new しない）
        let missing_devs: Vec<Device> = {
            let c = ctx.borrow();
            let Some(win) = c.window.as_ref() else {
                return;
            };
            devices
                .iter()
                .filter(|d| !win.tiles.contains_key(&d.id))
                .cloned()
                .collect()
        };
        let created: Vec<(String, DeviceTile)> = missing_devs
            .into_iter()
            .map(|d| {
                let id = d.id.clone();
                let tile = DeviceTile::new(ctx, d);
                (id, tile)
            })
            .collect();

        let mut c = ctx.borrow_mut();
        let Some(win) = c.window.as_mut() else {
            return;
        };
        for (id, tile) in created {
            win.wrap.append(&tile.button);
            win.tiles.insert(id, tile);
        }

        let mut seen = HashSet::new();
        let mut prev: Option<gtk::Widget> = None;
        for dev in &devices {
            if let Some(tile) = win.tiles.get(&dev.id) {
                let is_ready = ready_id.as_deref() == Some(dev.id.as_str());
                let is_sending = sending.contains(&dev.id);
                tile.update(dev, is_ready, pending.is_some(), is_sending);
                win.wrap.reorder_child_after(&tile.button, prev.as_ref());
                prev = Some(tile.button.clone().upcast());
                seen.insert(dev.id.clone());
            }
        }

        let to_remove: Vec<String> = win
            .tiles
            .keys()
            .filter(|id| !seen.contains(*id))
            .cloned()
            .collect();
        for id in to_remove {
            if let Some(tile) = win.tiles.remove(&id) {
                win.wrap.remove(&tile.button);
            }
        }

        if ready_id.is_some() && ready_id != win.focused_ready {
            if let Some(ref rid) = ready_id {
                if let Some(tile) = win.tiles.get(rid) {
                    tile.button.grab_focus();
                }
            }
        }
        win.focused_ready = ready_id.clone();

        if pending.is_some() {
            let ready_name = ready_id
                .as_deref()
                .and_then(|rid| devices.iter().find(|d| d.id == rid))
                .map(|d| d.name.as_str());
            let hint = if let Some(name) = ready_name {
                format!("{name} を押すと送信します")
            } else if !sendable_devices(&devices).is_empty() {
                "送り先の端末をクリックすると送信します".to_string()
            } else {
                "送信できる端末が見つかるのを待っています".to_string()
            };
            win.pending_hint.set_label(&hint);
        }
    }

    fn sync_accept(ctx: &Rc<RefCell<Self>>) {
        let mut c = ctx.borrow_mut();
        let kde_devs: Vec<Device> = c
            .devices
            .iter()
            .filter(|d| !d.id.starts_with("localsend:"))
            .cloned()
            .collect();
        let state = accept_state(&kde_devs);
        let Some(win) = c.window.as_mut() else {
            return;
        };
        win.accept_row.set_visible(state != "none");
        win.updating_toggle = true;
        if state == "accept" || state == "refuse" {
            win.accept_group.set_active_name(Some(state));
        } else {
            win.accept_group.set_active(gtk::INVALID_LIST_POSITION);
        }
        win.updating_toggle = false;

        let note = match state {
            "refuse" => {
                "受け入れない間は、こちらから端末へ送ることもできません (KDE Connect の共有機能ごと止まるため)。"
            }
            "mixed" => "端末ごとに設定が異なります。選ぶとすべての端末に適用します。",
            _ => "",
        };
        win.accept_note.set_label(note);
        win.accept_note.set_visible(!note.is_empty());
    }

    fn update_local_status(ctx: &Rc<RefCell<Self>>) {
        let c = ctx.borrow();
        let Some(win) = c.window.as_ref() else {
            return;
        };
        win.local_switch.set_sensitive(!c.preview);
        let err = c.localsend.error_message();
        let running = c.localsend.is_running();
        let receiving = c.localsend.is_receiving();
        let text = if c.preview {
            "表示の確認中です。LocalSend の通信は行いません".to_string()
        } else if !err.is_empty() {
            format!("LocalSend: {err}")
        } else if !c.local_transfer_status.is_empty() {
            c.local_transfer_status.clone()
        } else if running && receiving {
            if c.background {
                "LocalSend 受信待機中 · 窓を閉じても受信し続けます".to_string()
            } else {
                "LocalSend 受信待機中 · このウィンドウを開いている間だけ受信します".to_string()
            }
        } else if running {
            "LocalSend の受信はオフです。端末への送信はできます".to_string()
        } else {
            "LocalSend を起動しています…".to_string()
        };
        win.local_status.set_label(&text);
        win.local_status.set_tooltip_text(Some(&format!(
            "保存先: {}",
            c.localsend.download_dir().display()
        )));
    }

    fn toast(ctx: &Rc<RefCell<Self>>, title: &str) {
        let c = ctx.borrow();
        if c.shutting_down {
            return;
        }
        if let Some(win) = c.window.as_ref() {
            let toast = adw::Toast::new(title);
            toast.set_timeout(3);
            win.toast_overlay.add_toast(toast);
        }
    }

    fn set_pending(ctx: &Rc<RefCell<Self>>, payload: Payload) {
        {
            let mut c = ctx.borrow_mut();
            c.pending = Some(payload.clone());
            if let Some(win) = c.window.as_mut() {
                let icon = gio::ThemedIcon::from_names(payload_icons(&payload.kind));
                win.pending_icon.set_from_gicon(&icon);
                win.pending_heading.set_label(payload.heading());
                win.pending_label.set_label(&payload.describe());
                let tip = if payload.kind == PayloadKind::Files {
                    payload.uris.join("\n")
                } else {
                    payload.text.clone()
                };
                win.pending_label.set_tooltip_text(Some(&tip));
                win.pending_revealer.set_reveal_child(true);
                win.focused_ready = None;
            }
        }
        Self::sync_tiles(ctx);
    }

    fn clear_pending(ctx: &Rc<RefCell<Self>>) {
        {
            let mut c = ctx.borrow_mut();
            c.pending = None;
            if let Some(win) = c.window.as_mut() {
                win.pending_revealer.set_reveal_child(false);
                win.focused_ready = None;
            }
        }
        Self::sync_tiles(ctx);
    }

    fn tile_clicked(ctx: &Rc<RefCell<Self>>, device: Device) {
        if ctx.borrow().sending.contains(&device.id) {
            return;
        }
        if !device.can_send() {
            if device.reachable && !device.paired && !device.id.starts_with("localsend:") {
                if device.pair_requested && !device.pair_requested_by_peer {
                    let msg = if device.verification_key.is_empty() {
                        format!("{} のペア設定承認を待っています", device.name)
                    } else {
                        format!(
                            "{} のペア設定承認を待っています (確認キー: {})",
                            device.name, device.verification_key
                        )
                    };
                    Self::toast(ctx, &msg);
                    return;
                }
                let client = ctx.borrow().client.clone();
                let ctx_c = Rc::clone(ctx);
                let name = device.name.clone();
                let accept = device.pair_requested_by_peer;
                let key = device.verification_key.clone();
                client.pair_device(&device.id, accept, move |ok, err| {
                    if ok {
                        let msg = if accept {
                            format!("{name} とペア設定しました")
                        } else if key.is_empty() {
                            format!("{name} へペア設定リクエストを送りました")
                        } else {
                            format!("{name} へペア設定リクエストを送りました (確認キー: {key})")
                        };
                        Self::toast(&ctx_c, &msg);
                    } else {
                        Self::toast(&ctx_c, &format!("ペア設定に失敗しました: {err}"));
                    }
                });
                return;
            }
            let msg = if !device.reachable {
                format!("{} に接続できません", device.name)
            } else if !device.share_enabled {
                format!(
                    "{} との共有はオフです。「受け入れる」にすると送れます",
                    device.name
                )
            } else {
                format!(
                    "{} の共有機能を準備しています。少し待ってから送ってください",
                    device.name
                )
            };
            Self::toast(ctx, &msg);
            return;
        }
        let pending = ctx.borrow().pending.clone();
        if let Some(p) = pending {
            Self::send(ctx, device, p, true);
        } else {
            Self::choose_files(ctx, device);
        }
    }

    fn choose_files(ctx: &Rc<RefCell<Self>>, device: Device) {
        let Some(parent) = ctx.borrow().window.as_ref().map(|w| w.window.clone()) else {
            return;
        };
        let dialog = gtk::FileDialog::builder()
            .title(format!("{} へ送るファイル", device.name))
            .accept_label("送信")
            .modal(true)
            .build();
        let ctx_c = Rc::clone(ctx);
        let dev_id = device.id;
        dialog.open_multiple(Some(&parent), gio::Cancellable::NONE, move |res| {
            let files = match res {
                Ok(list) => list,
                Err(err) => {
                    if !err.matches(gtk::DialogError::Dismissed)
                        && !err.matches(gtk::DialogError::Cancelled)
                    {
                        Self::toast(&ctx_c, &format!("ファイルを選べませんでした: {}", err.message()));
                    }
                    return;
                }
            };
            let mut uris = Vec::new();
            for i in 0..files.n_items() {
                if let Some(obj) = files.item(i) {
                    if let Ok(f) = obj.downcast::<gio::File>() {
                        uris.push(file_to_uri(&f));
                    }
                }
            }
            if uris.is_empty() {
                return;
            }
            let current = ctx_c
                .borrow()
                .devices
                .iter()
                .find(|d| d.id == dev_id)
                .cloned();
            let Some(dev) = current.filter(|d| d.can_send()) else {
                Self::toast(&ctx_c, "選んでいる間に端末との接続が切れました");
                return;
            };
            Self::send(&ctx_c, dev, Payload::files(uris), false);
        });
    }

    fn send(ctx: &Rc<RefCell<Self>>, device: Device, mut payload: Payload, from_pending: bool) {
        if ctx.borrow().sending.contains(&device.id) {
            return;
        }
        let mut note = String::new();
        if payload.kind == PayloadKind::Files {
            let (uris, rejected) = split_sendable(&payload.uris);
            note = describe_rejections(&rejected);
            if uris.is_empty() {
                let msg = if note.is_empty() {
                    "送れるファイルがありません".to_string()
                } else {
                    format!("送れません — {note}")
                };
                Self::toast(ctx, &msg);
                return;
            }
            payload = Payload::files(uris);
        }

        let original_pending = ctx.borrow().pending.clone();
        ctx.borrow_mut().sending.insert(device.id.clone());
        Self::sync_tiles(ctx);

        if device.id.starts_with("localsend:") {
            let localsend = {
                let mut c = ctx.borrow_mut();
                c.local_transfer_status = format!("{} の確認を待っています／送信中…", device.name);
                c.pending_local_shares.insert(
                    device.id.clone(),
                    PendingShare {
                        device_name: device.name.clone(),
                        payload: payload.clone(),
                        note,
                        from_pending,
                        original_pending,
                    },
                );
                c.localsend.clone()
            };
            Self::update_local_status(ctx);
            localsend.share(device.id, payload);
        } else {
            let client = ctx.borrow().client.clone();
            let ctx_c = Rc::clone(ctx);
            let dev_id = device.id.clone();
            let dev_name = device.name.clone();
            let payload_c = payload.clone();
            client.share(&device.id, &payload, move |ok, message| {
                ctx_c.borrow_mut().sending.remove(&dev_id);
                Self::sync_tiles(&ctx_c);
                if !ok {
                    Self::toast(&ctx_c, &format!("送信できませんでした: {message}"));
                    return;
                }
                let mut text = sent_message(&dev_name, &payload_c);
                if !note.is_empty() {
                    text.push_str(&format!(" — {note}"));
                }
                Self::toast(&ctx_c, &text);
                if from_pending && ctx_c.borrow().pending == original_pending {
                    Self::clear_pending(&ctx_c);
                }
            });
        }
    }

    fn ensure_window(ctx: &Rc<RefCell<Self>>) -> adw::ApplicationWindow {
        if let Some(display) = gdk::Display::default() {
            glass::refresh_accent_style(&display);
        }
        if let Some(win) = ctx.borrow().window.as_ref() {
            return win.window.clone();
        }
        let app = ctx.borrow().app.clone();
        let local_receiving = ctx.borrow().localsend.is_receiving();

        let window = adw::ApplicationWindow::builder()
            .application(&app)
            .title(APP_NAME)
            .default_width(640)
            .default_height(640)
            .build();
        window.set_size_request(400, 440);
        window.add_css_class("airdrop-window");

        let toolbar_view = adw::ToolbarView::new();
        window.set_content(Some(&toolbar_view));

        let header = adw::HeaderBar::new();
        let window_title = adw::WindowTitle::new(APP_NAME, "");
        header.set_title_widget(Some(&window_title));

        let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh_btn.set_tooltip_text(Some("端末の一覧を更新"));
        refresh_btn.set_action_name(Some("app.refresh"));
        header.pack_end(&refresh_btn);

        let direct_btn = gtk::Button::from_icon_name("network-vpn-symbolic");
        direct_btn.set_tooltip_text(Some("Tailscale・IP で接続"));
        {
            let ctx_c = Rc::clone(ctx);
            direct_btn.connect_clicked(move |_| Self::open_direct_dialog(&ctx_c));
        }
        header.pack_end(&direct_btn);
        toolbar_view.add_top_bar(&header);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        toolbar_view.set_content(Some(&body));

        // Pending bar
        let pending_revealer = gtk::Revealer::new();
        pending_revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        let pbox = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        pbox.add_css_class("airdrop-pending");
        pbox.set_margin_start(16);
        pbox.set_margin_end(16);
        pbox.set_margin_top(10);
        let pending_icon = gtk::Image::builder()
            .pixel_size(24)
            .valign(gtk::Align::Center)
            .build();
        pending_icon.add_css_class("airdrop-pending-icon");
        pbox.append(&pending_icon);

        let plabels = gtk::Box::new(gtk::Orientation::Vertical, 2);
        plabels.set_hexpand(true);
        plabels.set_valign(gtk::Align::Center);
        let pending_heading = gtk::Label::builder().xalign(0.0).build();
        pending_heading.add_css_class("airdrop-pending-heading");
        plabels.append(&pending_heading);
        let pending_label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::Middle)
            .build();
        pending_label.add_css_class("airdrop-pending-label");
        plabels.append(&pending_label);
        let pending_hint = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        pending_hint.add_css_class("airdrop-pending-hint");
        plabels.append(&pending_hint);
        pbox.append(&plabels);

        let cancel_btn = gtk::Button::from_icon_name("window-close-symbolic");
        cancel_btn.add_css_class("flat");
        cancel_btn.add_css_class("circular");
        cancel_btn.set_valign(gtk::Align::Center);
        cancel_btn.set_tooltip_text(Some("送るのをやめる (Esc)"));
        {
            let ctx_c = Rc::clone(ctx);
            cancel_btn.connect_clicked(move |_| Self::clear_pending(&ctx_c));
        }
        pbox.append(&cancel_btn);
        pending_revealer.set_child(Some(&pbox));
        body.append(&pending_revealer);

        // Stack
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);

        // Loading page
        let loading_box = gtk::Box::new(gtk::Orientation::Vertical, 14);
        loading_box.set_valign(gtk::Align::Center);
        loading_box.set_halign(gtk::Align::Center);
        let spinner = adw::Spinner::new();
        spinner.set_size_request(32, 32);
        loading_box.append(&spinner);
        let loading_lbl = gtk::Label::new(Some("近くのデバイスを探しています…"));
        loading_lbl.add_css_class("airdrop-muted");
        loading_box.append(&loading_lbl);
        stack.add_named(&loading_box, Some("loading"));

        // Devices stage
        let stage = gtk::Box::new(gtk::Orientation::Vertical, 18);
        stage.add_css_class("airdrop-stage");
        stage.set_valign(gtk::Align::Center);
        stage.set_margin_top(24);
        stage.set_margin_bottom(24);
        stage.set_margin_start(20);
        stage.set_margin_end(20);
        let stage_title = gtk::Label::new(Some("近くのデバイス"));
        stage_title.add_css_class("airdrop-section");
        stage.append(&stage_title);

        let wrap = adw::WrapBox::new();
        wrap.set_child_spacing(22);
        wrap.set_line_spacing(18);
        wrap.set_halign(gtk::Align::Center);
        wrap.set_align(0.5);
        stage.append(&wrap);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_child(Some(&stage));
        scroller.add_css_class("airdrop-stage-scroller");
        stack.add_named(&scroller, Some("devices"));

        // Empty page
        let empty_page = adw::StatusPage::builder()
            .icon_name("phone-symbolic")
            .title(EMPTY_TITLE)
            .description(EMPTY_NO_DEVICES)
            .build();
        empty_page.add_css_class("airdrop-empty");
        let empty_btns = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        empty_btns.set_halign(gtk::Align::Center);
        let retry_btn = gtk::Button::with_label("再試行");
        retry_btn.add_css_class("pill");
        retry_btn.set_action_name(Some("app.retry"));
        empty_btns.append(&retry_btn);
        if let Some(kde_app) = gio::DesktopAppInfo::new(KDECONNECT_APP_ID) {
            let open_kde = gtk::Button::with_label("KDE Connect を開く");
            open_kde.add_css_class("pill");
            open_kde.add_css_class("suggested-action");
            let ctx_c = Rc::clone(ctx);
            let win_c = window.clone();
            open_kde.connect_clicked(move |_| {
                let launch_ctx = gtk::prelude::RootExt::display(&win_c).app_launch_context();
                if let Err(err) = kde_app.launch(&[], Some(&launch_ctx)) {
                    Self::toast(&ctx_c, &format!("KDE Connect を開けませんでした: {}", err.message()));
                }
            });
            empty_btns.append(&open_kde);
        }
        empty_page.set_child(Some(&empty_btns));
        stack.add_named(&empty_page, Some("empty"));

        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_child(Some(&stack));
        toast_overlay.set_vexpand(true);
        body.append(&toast_overlay);

        // Footer
        let footer = gtk::Box::new(gtk::Orientation::Vertical, 8);
        footer.add_css_class("airdrop-footer");
        let emblem = gtk::Image::from_icon_name(APP_ID);
        emblem.set_pixel_size(52);
        emblem.add_css_class("airdrop-emblem");
        footer.append(&emblem);

        let hint = gtk::Label::new(Some(HINT_TEXT));
        hint.set_wrap(true);
        hint.set_justify(gtk::Justification::Center);
        hint.add_css_class("airdrop-hint");
        footer.append(&hint);

        let accept_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        accept_row.set_halign(gtk::Align::Center);
        let accept_lbl = gtk::Label::new(Some("KDE Connect の共有:"));
        accept_lbl.add_css_class("airdrop-accept-label");
        accept_row.append(&accept_lbl);

        let accept_group = adw::ToggleGroup::new();
        accept_group.add_css_class("airdrop-accept");
        let t_accept = adw::Toggle::new();
        t_accept.set_name(Some("accept"));
        t_accept.set_label(Some("受け入れる"));
        let t_refuse = adw::Toggle::new();
        t_refuse.set_name(Some("refuse"));
        t_refuse.set_label(Some("受け入れない"));
        accept_group.add(t_accept);
        accept_group.add(t_refuse);
        {
            let ctx_c = Rc::clone(ctx);
            accept_group.connect_active_name_notify(move |grp| {
                if ctx_c.borrow().window.as_ref().is_none_or(|w| w.updating_toggle) {
                    return;
                }
                let Some(name) = grp.active_name() else {
                    return;
                };
                let enabled = match name.as_str() {
                    "accept" => true,
                    "refuse" => false,
                    _ => return,
                };
                let (targets, client) = {
                    let c = ctx_c.borrow();
                    let t: Vec<String> = c
                        .devices
                        .iter()
                        .filter(|d| {
                            d.paired && !d.id.starts_with("localsend:") && d.share_enabled != enabled
                        })
                        .map(|d| d.id.clone())
                        .collect();
                    (t, c.client.clone())
                };
                if targets.is_empty() {
                    return;
                }
                grp.set_sensitive(false);
                let grp_c = grp.clone();
                let ctx_d = Rc::clone(&ctx_c);
                client.set_share_enabled(targets, enabled, move |ok, msg| {
                    grp_c.set_sensitive(true);
                    if !ok {
                        Self::toast(&ctx_d, &format!("切り替えられませんでした: {msg}"));
                        Self::sync_accept(&ctx_d);
                    }
                });
            });
        }
        accept_row.append(&accept_group);
        footer.append(&accept_row);

        let accept_note = gtk::Label::new(None);
        accept_note.set_wrap(true);
        accept_note.set_justify(gtk::Justification::Center);
        accept_note.set_max_width_chars(52);
        accept_note.add_css_class("airdrop-note");
        footer.append(&accept_note);

        let local_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        local_row.set_halign(gtk::Align::Center);
        let local_lbl = gtk::Label::new(Some("LocalSend の受信を許可"));
        local_lbl.add_css_class("airdrop-accept-label");
        local_row.append(&local_lbl);
        let local_switch = gtk::Switch::new();
        local_switch.set_valign(gtk::Align::Center);
        local_switch.set_active(local_receiving);
        local_switch.set_tooltip_text(Some("受信のたびに確認します。オフでも送信はできます"));
        {
            let ctx_c = Rc::clone(ctx);
            local_switch.connect_active_notify(move |sw| {
                let active = sw.is_active();
                let (localsend, dlg) = {
                    let c = ctx_c.borrow();
                    (c.localsend.clone(), c.receive_dialog.clone())
                };
                localsend.set_receiving(active);
                if !active {
                    if let Some(d) = dlg {
                        d.close();
                    }
                }
                Self::update_local_status(&ctx_c);
            });
        }
        local_row.append(&local_switch);
        footer.append(&local_row);

        let local_status = gtk::Label::new(None);
        local_status.set_wrap(true);
        local_status.set_justify(gtk::Justification::Center);
        local_status.set_max_width_chars(52);
        local_status.add_css_class("airdrop-note");
        footer.append(&local_status);
        body.append(&footer);

        // Escape shortcut
        let shortcut_ctrl = gtk::ShortcutController::new();
        {
            let ctx_c = Rc::clone(ctx);
            let action = gtk::CallbackAction::new(move |_, _| {
                if ctx_c.borrow().pending.is_some() {
                    Self::clear_pending(&ctx_c);
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            let trigger = gtk::ShortcutTrigger::parse_string("Escape").unwrap();
            shortcut_ctrl.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(action)));
        }
        window.add_controller(shortcut_ctrl);

        ctx.borrow_mut().window = Some(WindowUi {
            window: window.clone(),
            window_title,
            pending_revealer,
            pending_icon,
            pending_heading,
            pending_label,
            pending_hint,
            stack,
            wrap,
            empty_page,
            toast_overlay,
            accept_row,
            accept_group,
            accept_note,
            local_switch,
            local_status,
            tiles: HashMap::new(),
            updating_toggle: false,
            focused_ready: None,
        });

        Self::apply_state(ctx);
        window
    }

    fn open_direct_dialog(ctx: &Rc<RefCell<Self>>) {
        if ctx.borrow().preview {
            Self::toast(ctx, "プレビューモードでは接続できません。");
            return;
        }
        let Some(parent) = ctx.borrow().window.as_ref().map(|w| w.window.clone()) else {
            return;
        };

        let dialog = adw::Dialog::builder().content_width(440).build();
        let tv = adw::ToolbarView::new();
        dialog.set_child(Some(&tv));
        let hb = adw::HeaderBar::new();
        hb.set_title_widget(Some(&adw::WindowTitle::new("直接接続", "")));
        tv.add_top_bar(&hb);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_margin_top(18);
        body.set_margin_bottom(18);
        body.set_margin_start(18);
        body.set_margin_end(18);
        tv.set_content(Some(&body));

        let host_entry = gtk::Entry::builder()
            .placeholder_text("IPv4 または MagicDNS")
            .build();
        body.append(&host_entry);

        let backend = gtk::DropDown::from_strings(&["LocalSend", "KDE Connect"]);
        backend.set_selected(0);
        body.append(&backend);

        let port_entry = gtk::Entry::builder()
            .text("53317")
            .placeholder_text("ポート")
            .build();
        body.append(&port_entry);

        let enc_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        enc_box.append(&gtk::Label::new(Some("HTTPS (暗号化)")));
        let encryption = gtk::Switch::new();
        encryption.set_active(true);
        enc_box.append(&encryption);
        body.append(&enc_box);

        let note = gtk::Label::new(Some(
            "Tailscale に接続済みで、対応するアプリが起動していることを確認してください。\nKDE Connect は初回のみ設定画面でペア設定が必要です。",
        ));
        note.set_wrap(true);
        note.set_xalign(0.0);
        body.append(&note);

        let connect_btn = gtk::Button::with_label("接続");
        connect_btn.add_css_class("suggested-action");
        body.append(&connect_btn);

        let status_lbl = gtk::Label::new(None);
        status_lbl.set_wrap(true);
        status_lbl.set_xalign(0.0);
        body.append(&status_lbl);

        {
            let pe = port_entry.clone();
            let eb = enc_box.clone();
            backend.connect_selected_notify(move |dd| {
                let is_kde = dd.selected() == 1;
                pe.set_visible(!is_kde);
                eb.set_visible(!is_kde);
            });
        }

        let closed = Rc::new(RefCell::new(false));
        {
            let closed_c = Rc::clone(&closed);
            dialog.connect_closed(move |_| {
                *closed_c.borrow_mut() = true;
            });
        }

        {
            let ctx_c = Rc::clone(ctx);
            let closed_c = Rc::clone(&closed);
            let dlg_c = dialog.clone();
            let he = host_entry.clone();
            let be = backend.clone();
            let pe = port_entry.clone();
            let enc = encryption.clone();
            let btn = connect_btn.clone();
            let sl = status_lbl.clone();

            connect_btn.connect_clicked(move |_| {
                if *closed_c.borrow() {
                    return;
                }
                let host = he.text().trim().to_string();
                if host.is_empty() {
                    sl.set_text("ホストを入力してください。");
                    return;
                }
                he.set_sensitive(false);
                be.set_sensitive(false);
                pe.set_sensitive(false);
                enc.set_sensitive(false);
                btn.set_sensitive(false);
                sl.set_text("");

                let on_done: Box<dyn FnOnce(bool, String)> = {
                    let closed_d = Rc::clone(&closed_c);
                    let ctx_d = Rc::clone(&ctx_c);
                    let dlg_d = dlg_c.clone();
                    let he_d = he.clone();
                    let be_d = be.clone();
                    let pe_d = pe.clone();
                    let enc_d = enc.clone();
                    let btn_d = btn.clone();
                    let sl_d = sl.clone();
                    Box::new(move |ok, message| {
                        if *closed_d.borrow() || ctx_d.borrow().shutting_down {
                            return;
                        }
                        if ok {
                            dlg_d.close();
                            Self::toast(&ctx_d, &message);
                        } else {
                            he_d.set_sensitive(true);
                            be_d.set_sensitive(true);
                            pe_d.set_sensitive(true);
                            enc_d.set_sensitive(true);
                            btn_d.set_sensitive(true);
                            sl_d.set_text(&message);
                        }
                    })
                };

                if be.selected() == 0 {
                    let port = pe.text().trim().to_string();
                    let proto = if enc.is_active() { "https" } else { "http" };
                    let (req_id, localsend) = {
                        let mut c = ctx_c.borrow_mut();
                        c.next_direct_id += 1;
                        let id = c.next_direct_id;
                        c.direct_callbacks.insert(id, on_done);
                        (id, c.localsend.clone())
                    };
                    localsend.connect_direct(req_id, &host, &port, proto);
                } else {
                    let client = ctx_c.borrow().client.clone();
                    client.add_custom_device(&host, on_done);
                }
            });
        }

        dialog.present(Some(&parent));
    }

    fn show_receive_prompt(
        ctx: &Rc<RefCell<Self>>,
        request: ReceiveRequest,
        respond: mpsc::Sender<bool>,
    ) {
        {
            let c = ctx.borrow();
            if c.shutting_down || !c.localsend.is_receiving() {
                let _ = respond.send(false);
                return;
            }
        }
        let window = Self::ensure_window(ctx);
        window.present();

        let mut names: Vec<String> = request
            .files
            .iter()
            .take(8)
            .map(|f| format!("• {}", f.name))
            .collect();
        if request.files.len() > 8 {
            names.push(format!("ほか {} 項目", request.files.len() - 8));
        }
        let size = glib::format_size(request.total_size);
        let download_dir = ctx.borrow().localsend.download_dir().display().to_string();
        let body = format!(
            "{} から {} 項目（{}）\n\n{}\n\n保存先: {}",
            request.sender,
            request.files.len(),
            size,
            names.join("\n"),
            download_dir
        );

        let dialog = adw::AlertDialog::builder()
            .heading("LocalSend のファイルを受け取りますか？")
            .body(&body)
            .body_use_markup(false)
            .default_response("reject")
            .close_response("reject")
            .build();
        dialog.add_response("reject", "受け取らない");
        dialog.add_response("accept", "受け取る");
        dialog.set_response_appearance("accept", adw::ResponseAppearance::Suggested);

        ctx.borrow_mut().receive_dialog = Some(dialog.clone());
        let resolved = Rc::new(RefCell::new(false));
        let respond_rc = Rc::new(RefCell::new(Some(respond)));

        let timeout_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        {
            let res_c = Rc::clone(&resolved);
            let dlg_c = dialog.clone();
            let tid_c = Rc::clone(&timeout_id);
            let src = glib::timeout_add_seconds_local_once(90, move || {
                *tid_c.borrow_mut() = None;
                if !*res_c.borrow() {
                    dlg_c.close();
                }
            });
            *timeout_id.borrow_mut() = Some(src);
        }

        let ctx_c = Rc::clone(ctx);
        let res_c = Rc::clone(&resolved);
        let tid_c = Rc::clone(&timeout_id);
        let dlg_c = dialog.clone();
        dialog.choose(&window, gio::Cancellable::NONE, move |choice| {
            if *res_c.borrow() {
                return;
            }
            *res_c.borrow_mut() = true;
            if let Some(src) = tid_c.borrow_mut().take() {
                src.remove();
            }
            {
                let mut c = ctx_c.borrow_mut();
                if c.receive_dialog.as_ref() == Some(&dlg_c) {
                    c.receive_dialog = None;
                }
            }
            let accepted = choice == "accept"
                && !ctx_c.borrow().shutting_down
                && ctx_c.borrow().localsend.is_receiving();
            if let Some(tx) = respond_rc.borrow_mut().take() {
                let _ = tx.send(accepted);
            }
        });
    }

    fn start_local(ctx: &Rc<RefCell<Self>>) {
        let localsend = {
            let mut c = ctx.borrow_mut();
            if c.preview || c.shutting_down || c.local_starting || c.localsend.is_running() {
                return;
            }
            c.local_starting = true;
            c.localsend.clone()
        };
        std::thread::spawn(move || {
            localsend.start();
        });
    }

    fn refresh_all(ctx: &Rc<RefCell<Self>>, autostart: bool) {
        let (client, preview, localsend) = {
            let c = ctx.borrow();
            (c.client.clone(), c.preview, c.localsend.clone())
        };
        client.refresh(autostart);
        if !preview {
            if localsend.is_running() {
                localsend.refresh();
            } else {
                Self::start_local(ctx);
            }
        }
    }

    fn handle_localsend_event(ctx: &Rc<RefCell<Self>>, ev: LocalSendEvent) {
        if ctx.borrow().shutting_down {
            return;
        }
        match ev {
            LocalSendEvent::DevicesChanged(devs) => {
                ctx.borrow_mut().local_devices = devs;
                Self::apply_state(ctx);
            }
            LocalSendEvent::Status(_) => {
                ctx.borrow_mut().local_starting = false;
                Self::update_local_status(ctx);
                Self::apply_state(ctx);
            }
            LocalSendEvent::Received(msg) => {
                Self::update_local_status(ctx);
                Self::toast(ctx, &msg);
                let notif = gio::Notification::new("LocalSend で受信しました");
                notif.set_body(Some(&msg));
                ctx.borrow()
                    .app
                    .send_notification(Some("localsend-received"), &notif);
                Self::apply_state(ctx);
            }
            LocalSendEvent::Error(msg) => {
                ctx.borrow_mut().local_starting = false;
                Self::update_local_status(ctx);
                Self::toast(ctx, &msg);
                Self::apply_state(ctx);
            }
            LocalSendEvent::ReceivePrompt { request, respond } => {
                Self::show_receive_prompt(ctx, request, respond);
            }
            LocalSendEvent::ShareDone {
                device_id,
                ok,
                message,
            } => {
                let pending_share = {
                    let mut c = ctx.borrow_mut();
                    c.sending.remove(&device_id);
                    c.local_transfer_status.clear();
                    c.pending_local_shares.remove(&device_id)
                };
                Self::update_local_status(ctx);
                Self::sync_tiles(ctx);
                let Some(ps) = pending_share else {
                    return;
                };
                if !ok {
                    Self::toast(ctx, &format!("送信できませんでした: {message}"));
                    return;
                }
                let mut text = sent_message(&ps.device_name, &ps.payload);
                if !ps.note.is_empty() {
                    text.push_str(&format!(" — {}", ps.note));
                }
                Self::toast(ctx, &text);
                if ps.from_pending && ctx.borrow().pending == ps.original_pending {
                    Self::clear_pending(ctx);
                }
            }
            LocalSendEvent::DirectDone { id, ok, message } => {
                let cb = ctx.borrow_mut().direct_callbacks.remove(&id);
                if let Some(f) = cb {
                    f(ok, message);
                }
            }
        }
    }
}

fn install_style(display: &gdk::Display) {
    let provider = gtk::CssProvider::new();
    provider.load_from_data(STYLE_CSS);
    glass::bind_color_scheme(display, &provider);
    gtk::style_context_add_provider_for_display(display, &provider, STYLE_PRIORITY);
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    app.add_main_option(
        "text",
        glib::Char::from(b't'),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "ファイルの代わりに文字を送る (URL ならリンクとして送る)",
        Some("文字列"),
    );
    app.add_main_option(
        "background",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "窓を開かず、受信の待ち受けだけバックグラウンドで続ける (窓が必要になったら開く)",
        None,
    );
    app.add_main_option(
        "",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::FilenameArray,
        "送るファイル",
        Some("[ファイル…]"),
    );
    app.set_option_context_summary(Some(
        "近くの端末へ、KDE Connect / LocalSend でファイルや文字を送ります。\n送り先は窓の中でクリックして選びます (勝手には送りません)。",
    ));

    let (ls_tx, ls_rx) = mpsc::channel::<LocalSendEvent>();
    let ls_rx = Rc::new(RefCell::new(Some(ls_rx)));
    let localsend = LocalSendClient::new(ls_tx, state_dir_default(), download_dir_default());

    let ctx_slot: Rc<RefCell<Option<Rc<RefCell<AppContext>>>>> = Rc::new(RefCell::new(None));
    let ctx_for_kde = Rc::clone(&ctx_slot);
    let client = KdeConnectClient::new(move |_state| {
        if let Some(ctx) = ctx_for_kde.borrow().as_ref() {
            AppContext::apply_state(ctx);
        }
    });

    let ctx = Rc::new(RefCell::new(AppContext {
        app: app.clone(),
        window: None,
        _glass: None,
        preview: false,
        shutting_down: false,
        background: false,
        hold_guard: None,
        local_starting: false,
        local_devices: Vec::new(),
        local_transfer_status: String::new(),
        receive_dialog: None,
        client,
        localsend,
        devices: Vec::new(),
        pending: None,
        sending: HashSet::new(),
        pending_local_shares: HashMap::new(),
        direct_callbacks: HashMap::new(),
        next_direct_id: 0,
    }));
    *ctx_slot.borrow_mut() = Some(Rc::clone(&ctx));

    // handle_local_options: 表示環境チェック (--help は GLib が先に処理する)
    app.connect_handle_local_options(|_, _| {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
            return -1;
        }
        eprintln!(
            "airdrop: 画面 (WAYLAND_DISPLAY / DISPLAY) が見つからないため、受信の確認画面を開けません。\
            デスクトップのセッションが起動し終えてから airdrop.service を起動し直してください \
            (systemctl --user restart airdrop.service)。"
        );
        1
    });

    // startup
    {
        let ctx_c = Rc::clone(&ctx);
        let ls_rx_c = Rc::clone(&ls_rx);
        app.connect_startup(move |application| {
            if let Some(display) = gdk::Display::default() {
                install_style(&display);
                ctx_c.borrow_mut()._glass = glass::install(
                    &display,
                    glass::find_settings("airdrop"),
                    GLASS_SELECTORS,
                    GLASS_LIGHT_RGB,
                    GLASS_DARK_RGB,
                    GLASS_PRIORITY,
                );
            }
            gtk::Window::set_default_icon_name(APP_ID);

            // Actions
            {
                let quit_act = gio::SimpleAction::new("quit", None);
                let ctx_q = Rc::clone(&ctx_c);
                quit_act.connect_activate(move |_, _| {
                    let (bg, win, app_ref) = {
                        let c = ctx_q.borrow();
                        (
                            c.background,
                            c.window.as_ref().map(|w| w.window.clone()),
                            c.app.clone(),
                        )
                    };
                    if bg {
                        if let Some(w) = win {
                            w.close();
                        }
                    } else {
                        app_ref.quit();
                    }
                });
                application.add_action(&quit_act);
                application.set_accels_for_action("app.quit", &["<Primary>q"]);
            }
            {
                let refresh_act = gio::SimpleAction::new("refresh", None);
                let ctx_r = Rc::clone(&ctx_c);
                refresh_act.connect_activate(move |_, _| AppContext::refresh_all(&ctx_r, false));
                application.add_action(&refresh_act);
                application.set_accels_for_action("app.refresh", &["<Primary>r"]);
            }
            {
                let retry_act = gio::SimpleAction::new("retry", None);
                let ctx_r = Rc::clone(&ctx_c);
                retry_act.connect_activate(move |_, _| AppContext::refresh_all(&ctx_r, true));
                application.add_action(&retry_act);
            }
            application.set_accels_for_action("window.close", &["<Primary>w"]);

            // SIGTERM / SIGINT
            for sig in [libc::SIGTERM, libc::SIGINT] {
                let app_s = application.clone();
                glib::unix_signal_add_local_once(sig, move || {
                    app_s.quit();
                });
            }

            // LocalSend イベントポーリング (50ms)
            if let Some(rx) = ls_rx_c.borrow_mut().take() {
                let ctx_e = Rc::clone(&ctx_c);
                glib::timeout_add_local(Duration::from_millis(50), move || {
                    if ctx_e.borrow().shutting_down {
                        return glib::ControlFlow::Break;
                    }
                    while let Ok(ev) = rx.try_recv() {
                        AppContext::handle_localsend_event(&ctx_e, ev);
                    }
                    glib::ControlFlow::Continue
                });
            }

            // Connect bus / LocalSend
            let fake_env = std::env::var("AIRDROP_FAKE_DEVICES").ok();
            let fake_mode = match fake_mode_from_env(fake_env.as_deref()) {
                Ok(m) => m,
                Err(err) => {
                    eprintln!("airdrop: {err}");
                    Some(crate::kdeconnect::FakeMode::Sample)
                }
            };
            if let Some(mode) = fake_mode {
                ctx_c.borrow_mut().preview = true;
                eprintln!("airdrop: AIRDROP_FAKE_DEVICES={mode:?} — 本物の KDE Connect は使いません");
                ctx_c.borrow().client.attach_fake(mode);
            } else {
                AppContext::start_local(&ctx_c);
                if let Some(conn) = application.dbus_connection() {
                    ctx_c.borrow().client.attach(conn);
                } else {
                    let ctx_b = Rc::clone(&ctx_c);
                    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |res| {
                        match res {
                            Ok(conn) => ctx_b.borrow().client.attach(conn),
                            Err(err) => ctx_b.borrow().client.fail(err.message()),
                        }
                    });
                }
            }
        });
    }

    // window-removed
    {
        let ctx_c = Rc::clone(&ctx);
        app.connect_window_removed(move |_, win| {
            let dlg = {
                let mut c = ctx_c.borrow_mut();
                let is_ours = c
                    .window
                    .as_ref()
                    .is_some_and(|w| w.window.upcast_ref::<gtk::Window>() == win);
                if !is_ours {
                    return;
                }
                c.window = None;
                c.receive_dialog.clone()
            };
            if let Some(d) = dlg {
                d.close();
            }
        });
    }

    // activate
    {
        let ctx_c = Rc::clone(&ctx);
        app.connect_activate(move |_| {
            let win = AppContext::ensure_window(&ctx_c);
            win.present();
        });
    }

    // command-line
    {
        let ctx_c = Rc::clone(&ctx);
        app.connect_command_line(move |application, cmd| {
            let opts = cmd.options_dict();
            let background = opts
                .lookup::<bool>("background")
                .ok()
                .flatten()
                .unwrap_or(false);
            let text = opts.lookup::<String>("text").ok().flatten();
            let raw_files: Vec<PathBuf> = opts
                .lookup::<Vec<PathBuf>>("")
                .ok()
                .flatten()
                .unwrap_or_default();

            let mut entries: Vec<(String, Option<PathBuf>)> = Vec::with_capacity(raw_files.len());
            for arg in raw_files {
                let file = cmd.create_file_for_arg(&arg);
                entries.push((file.uri().to_string(), file.path()));
            }

            let payload = match payload_from_arguments(&entries, text.as_deref()) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("airdrop: {err}");
                    return 2;
                }
            };

            if background {
                if payload.is_some() {
                    eprintln!(
                        "airdrop: --background はファイルや --text と一緒に使えません。送る場合は --background を外してください。"
                    );
                    return 2;
                }
                let mut c = ctx_c.borrow_mut();
                if !c.background {
                    c.background = true;
                    c.hold_guard = Some(application.hold());
                }
                return 0;
            }

            let win = AppContext::ensure_window(&ctx_c);
            if let Some(p) = payload {
                AppContext::set_pending(&ctx_c, p);
            }
            win.present();
            0
        });
    }

    // shutdown
    {
        let ctx_c = Rc::clone(&ctx);
        app.connect_shutdown(move |_| {
            let (dlg, localsend, client) = {
                let mut c = ctx_c.borrow_mut();
                c.shutting_down = true;
                (
                    c.receive_dialog.take(),
                    c.localsend.clone(),
                    c.client.clone(),
                )
            };
            if let Some(d) = dlg {
                d.close();
            }
            localsend.stop();
            client.stop();
        });
    }

    let mut args: Vec<String> = vec!["airdrop".to_string()];
    args.extend(std::env::args().skip(1));
    app.run_with_args(&args)
}
