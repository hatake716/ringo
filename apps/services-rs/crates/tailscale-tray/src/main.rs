//! Tailscale への接続をシステムトレイからオンオフする。
//!
//! 使い方: tailscale-tray <connect> <disconnect> [wl-copy]

use futures_util::StreamExt;
use ksni::{Category, MenuItem, ToolTip, Tray, TrayMethods};
use nix::sys::socket::{
    bind, recv, socket, AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType,
};
use std::env;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::process::Stdio;
use tokio::io::{unix::AsyncFd, AsyncWriteExt, Interest};
use tokio::process::Command;
use tokio::sync::mpsc;

const SYSTEMD: &str = "org.freedesktop.systemd1";
const UNIT_PATH: &str = "/org/freedesktop/systemd1/unit/tailscaled_2eservice";
const INTERFACE: &str = "tailscale0";
const SUDO: &str = "/run/current-system/sw/bin/sudo";

#[derive(Debug, PartialEq, Eq)]
struct State {
    backend: String,
    address: Option<String>,
    busy: bool,
    show_error: bool,
}

fn watch_addresses() -> io::Result<AsyncFd<OwnedFd>> {
    let fd = socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_CLOEXEC | SockFlag::SOCK_NONBLOCK,
        SockProtocol::NetlinkRoute,
    )?;
    let groups = nix::libc::RTMGRP_LINK | nix::libc::RTMGRP_IPV4_IFADDR;
    bind(fd.as_raw_fd(), &NetlinkAddr::new(0, groups as u32))?;
    // SAFETY: this OwnedFd is moved into AsyncFd and remains open until it drops.
    Ok(unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }?)
}

async fn address_changed(fd: &AsyncFd<OwnedFd>) -> io::Result<()> {
    // Only the notification is needed. Resample the current address after an overflow too.
    fd.async_io(Interest::READABLE, |fd| {
        match recv(fd.as_raw_fd(), &mut [0; 1], MsgFlags::empty()) {
            Ok(_) | Err(nix::errno::Errno::ENOBUFS) => Ok(()),
            Err(err) => Err(err.into()),
        }
    })
    .await
}

async fn backend_state(unit: &zbus::Proxy<'_>) -> (String, Option<String>) {
    let state: String = unit
        .get_property("ActiveState")
        .await
        .unwrap_or_else(|_| "unknown".into());
    if state != "active" {
        return (state, None);
    }
    let address = nix::ifaddrs::getifaddrs().ok().and_then(|mut addrs| {
        addrs.find_map(|iface| {
            if iface.interface_name != INTERFACE {
                return None;
            }
            Some(iface.address?.as_sockaddr_in()?.ip().to_string())
        })
    });
    if address.is_some() {
        ("connected".into(), address)
    } else {
        ("connecting".into(), None)
    }
}

struct TailscaleTray {
    connect: String,
    disconnect: String,
    wl_copy: String,
    state: State,
    completed: mpsc::Sender<bool>,
}

impl TailscaleTray {
    fn status_label(state: &State) -> String {
        let detail = match state.backend.as_str() {
            "connected" => match &state.address {
                Some(addr) => format!("接続中（{addr}）"),
                None => "接続中".into(),
            },
            "connecting" => "接続確立中".into(),
            "inactive" => "未接続".into(),
            "activating" => "起動中".into(),
            "deactivating" => "切断処理中".into(),
            "failed" => "起動失敗".into(),
            "unknown" => "状態を取得中".into(),
            other => other.to_string(),
        };
        format!("Tailscale {detail}")
    }

    fn trigger_change(&mut self, on: bool) {
        if self.state.busy {
            return;
        }
        self.state.show_error = false;
        self.state.busy = true;
        let script = if on {
            self.connect.clone()
        } else {
            self.disconnect.clone()
        };
        let completed = self.completed.clone();
        tokio::spawn(async move {
            let ok = Command::new(SUDO)
                .args(["-n", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success());
            let _ = completed.send(ok).await;
        });
    }

    fn copy_address(&self) {
        let addr = self.state.address.clone();
        let Some(addr) = addr else {
            return;
        };
        let wl_copy = self.wl_copy.clone();
        tokio::spawn(async move {
            if let Ok(mut child) = Command::new(&wl_copy)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(addr.as_bytes()).await;
                }
                let _ = child.wait().await;
            }
        });
    }
}

impl Tray for TailscaleTray {
    fn id(&self) -> String {
        "tailscale-control".into()
    }

    fn title(&self) -> String {
        "Tailscale".into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn icon_name(&self) -> String {
        let st = &self.state;
        if st.backend == "connected" {
            "network-vpn-symbolic".into()
        } else {
            "network-vpn-disabled-symbolic".into()
        }
    }

    fn tool_tip(&self) -> ToolTip {
        let st = &self.state;
        ToolTip {
            title: Self::status_label(st),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let st = &self.state;
        let running = matches!(
            st.backend.as_str(),
            "connected" | "connecting" | "activating" | "deactivating"
        );
        let mut items = vec![
            ksni::menu::StandardItem {
                label: Self::status_label(st),
                enabled: false,
                ..Default::default()
            }
            .into(),
            ksni::menu::StandardItem {
                label: "接続する".into(),
                enabled: !st.busy && !running,
                activate: Box::new(|this: &mut Self| this.trigger_change(true)),
                ..Default::default()
            }
            .into(),
            ksni::menu::StandardItem {
                label: "切断する".into(),
                enabled: !st.busy && running,
                activate: Box::new(|this: &mut Self| this.trigger_change(false)),
                ..Default::default()
            }
            .into(),
            ksni::menu::StandardItem {
                label: "この端末の IP をコピー".into(),
                enabled: st.address.is_some(),
                activate: Box::new(|this: &mut Self| this.copy_address()),
                ..Default::default()
            }
            .into(),
        ];

        if st.show_error {
            items.push(
                ksni::menu::StandardItem {
                    label: "操作に失敗しました。もう一度お試しください".into(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }
        items
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    // Accept the former SYSTEMCTL IP positions for existing service overrides.
    let wl_copy = match args.len() {
        3 | 4 => args.get(3),
        5 | 6 => args.get(5),
        _ => return Err("usage: tailscale-tray CONNECT DISCONNECT [WL_COPY]".into()),
    }
    .cloned()
    .unwrap_or_else(|| "wl-copy".into());

    let conn = zbus::Connection::system().await?;
    let manager = zbus::Proxy::new(
        &conn,
        SYSTEMD,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(SYSTEMD)?
        .path(UNIT_PATH)?
        .interface("org.freedesktop.DBus.Properties")?
        .member("PropertiesChanged")?
        .arg(0, "org.freedesktop.systemd1.Unit")?
        .build();
    let mut changes = zbus::MessageStream::for_match_rule(rule, &conn, None).await?;
    let addresses = watch_addresses()?;
    manager.call::<_, _, ()>("Subscribe", &()).await?;
    let unit: zbus::Proxy<'_> = zbus::proxy::Builder::new(&conn)
        .destination(SYSTEMD)?
        .path(UNIT_PATH)?
        .interface("org.freedesktop.systemd1.Unit")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;

    let (completed, mut results) = mpsc::channel(1);
    let (backend, address) = backend_state(&unit).await;
    let handle = TailscaleTray {
        connect: args[1].clone(),
        disconnect: args[2].clone(),
        wl_copy,
        state: State {
            backend,
            address,
            busy: false,
            show_error: false,
        },
        completed,
    }
    .assume_sni_available(true)
    .spawn()
    .await?;

    loop {
        let result = tokio::select! {
            signal = changes.next() => {
                signal.ok_or("systemd signal subscription closed")??;
                None
            }
            event = address_changed(&addresses) => { event?; None }
            Some(ok) = results.recv() => Some(ok),
        };
        let (backend, address) = backend_state(&unit).await;
        handle
            .update(|tray| {
                tray.state.backend = backend;
                tray.state.address = address;
                if let Some(ok) = result {
                    tray.state.show_error = !ok;
                    tray.state.busy = false;
                }
            })
            .await;
    }
}
