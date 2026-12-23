//! Windows の再起動を QEMU の SHUTDOWN イベントから見分け、
//! GPU 返却後の起動し直しを /run/win11-reboot.requested で予約する。

use libc::{c_char, c_int, c_longlong, c_uint, c_void};
use serde_json::Value;
use std::ffi::CStr;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Mutex;
use win11_libvirt::ffi::{
    event_add_timeout, event_register_default_impl, event_run_default_impl, raw_domain_identity,
    Connection, VirConnectPtr, VirDomainPtr,
};

const URI: &str = "qemu:///system";
const DOMAIN: &str = "win11";
const UUID: &str = "62d7971a-cb77-4a47-9386-c6b1e4d3a3fb";
const REBOOT_MARKER: &str = "/run/win11-reboot.requested";

#[derive(Debug, Clone)]
struct ShutdownEvent {
    domain_name: String,
    domain_uuid: String,
    details: String,
}

/// SHUTDOWN イベントの中身が、ゲスト自身による再起動かどうか。
fn guest_reset(details: &str) -> bool {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(details) else {
        return false;
    };
    map.get("guest").and_then(Value::as_bool) == Some(true)
        && map.get("reason").and_then(Value::as_str) == Some("guest-reset")
}

unsafe extern "C" fn on_shutdown(
    _conn: VirConnectPtr,
    dom: VirDomainPtr,
    _event: *const c_char,
    _seconds: c_longlong,
    _micros: c_uint,
    details: *const c_char,
    opaque: *mut c_void,
) {
    if opaque.is_null() {
        return;
    }
    let Some((domain_name, domain_uuid)) = raw_domain_identity(dom) else {
        return;
    };
    let details_str = if details.is_null() {
        String::new()
    } else {
        CStr::from_ptr(details).to_string_lossy().into_owned()
    };
    let queue = &*(opaque as *const Mutex<Vec<ShutdownEvent>>);
    if let Ok(mut guard) = queue.lock() {
        guard.push(ShutdownEvent {
            domain_name,
            domain_uuid,
            details: details_str,
        });
    }
}

unsafe extern "C" fn on_timeout(_timer: c_int, _opaque: *mut c_void) {}

fn touch(path: &Path) -> io::Result<()> {
    OpenOptions::new().create(true).write(true).open(path)?;
    Ok(())
}

fn handle_events(events: &[ShutdownEvent], marker: &Path) -> io::Result<()> {
    for ev in events {
        if ev.domain_name != DOMAIN || ev.domain_uuid != UUID {
            continue;
        }
        println!("win11 の SHUTDOWN イベント: {}", ev.details);
        let _ = io::stdout().flush();
        if guest_reset(&ev.details) {
            touch(marker)?;
            println!("win11 の再起動を検出しました。GPU をホストへ戻した後で起動し直します");
            let _ = io::stdout().flush();
        }
    }
    Ok(())
}

fn notify_ready() -> Result<(), String> {
    let Some(sock_path) = std::env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let s = sock_path.to_string_lossy();
    if s.is_empty() {
        return Ok(());
    }
    let sock_bytes = s.as_bytes();
    if let Some(rest) = sock_bytes.strip_prefix(b"@") {
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
            if fd < 0 {
                return Err(format!("sd_notify socket 作成失敗: {}", io::Error::last_os_error()));
            }
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            if 1 + rest.len() > addr.sun_path.len() {
                libc::close(fd);
                return Err("NOTIFY_SOCKET が長すぎます".to_string());
            }
            addr.sun_path[0] = 0;
            for (i, &b) in rest.iter().enumerate() {
                addr.sun_path[1 + i] = b as libc::c_char;
            }
            let addr_len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + rest.len();
            let payload = b"READY=1";
            let sent = libc::sendto(
                fd,
                payload.as_ptr() as *const libc::c_void,
                payload.len(),
                0,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                addr_len as libc::socklen_t,
            );
            libc::close(fd);
            if sent != payload.len() as isize {
                return Err("NOTIFY_SOCKET への READY=1 送信に失敗".to_string());
            }
        }
        return Ok(());
    }
    let sock = UnixDatagram::unbound().map_err(|e| format!("sd_notify socket 作成失敗: {e}"))?;
    sock.send_to(b"READY=1", Path::new(&sock_path))
        .map_err(|e| format!("NOTIFY_SOCKET への READY=1 送信に失敗: {e}"))?;
    Ok(())
}

fn watch() -> Result<(), String> {
    event_register_default_impl()?;
    // QEMU のイベント購読は読み取り専用接続では許可されない。
    let conn = Connection::open(URI)?;
    conn.set_keep_alive(5, 3)?;

    let queue = Box::new(Mutex::new(Vec::<ShutdownEvent>::new()));
    let queue_ptr = (&*queue) as *const Mutex<Vec<ShutdownEvent>> as *mut c_void;

    unsafe {
        conn.register_qemu_monitor_event("SHUTDOWN", Some(on_shutdown), queue_ptr, 0)?;
    }
    // 接続が切れて監視対象 fd が消えても is_alive() の再確認まで無期限に待たない。
    event_add_timeout(5000, Some(on_timeout), std::ptr::null_mut())?;

    notify_ready()?;

    let marker = Path::new(REBOOT_MARKER);
    while conn.is_alive() {
        event_run_default_impl()?;
        let drained: Vec<ShutdownEvent> = {
            let mut guard = queue.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        if !drained.is_empty() {
            handle_events(&drained, marker).map_err(|e| e.to_string())?;
        }
    }

    Err("libvirt の接続が切れました".to_string())
}

fn main() -> ExitCode {
    match watch() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("win11-reboot-watch: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_guest_initiated_reset_counts_as_reboot() {
        assert!(guest_reset(r#"{"guest":true,"reason":"guest-reset"}"#));
        assert!(!guest_reset(r#"{"guest":true,"reason":"guest-shutdown"}"#));
        assert!(!guest_reset(r#"{"guest":false,"reason":"guest-reset"}"#));
        assert!(!guest_reset(r#"{"guest":false,"reason":"host-signal"}"#));
        assert!(!guest_reset(""));
        assert!(!guest_reset("not-json"));
    }

    #[test]
    fn handle_events_touches_marker_only_for_matching_win11_reset() {
        let tmp = std::env::temp_dir().join(format!("win11-reboot-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);

        // 別ドメインは無視
        let other = vec![ShutdownEvent {
            domain_name: "ubuntu".into(),
            domain_uuid: UUID.into(),
            details: r#"{"guest":true,"reason":"guest-reset"}"#.into(),
        }];
        handle_events(&other, &tmp).unwrap();
        assert!(!tmp.exists());

        // win11 の通常シャットダウンは無視
        let shutdown = vec![ShutdownEvent {
            domain_name: DOMAIN.into(),
            domain_uuid: UUID.into(),
            details: r#"{"guest":true,"reason":"guest-shutdown"}"#.into(),
        }];
        handle_events(&shutdown, &tmp).unwrap();
        assert!(!tmp.exists());

        // win11 の guest-reset でマーカー作成
        let reset = vec![ShutdownEvent {
            domain_name: DOMAIN.into(),
            domain_uuid: UUID.into(),
            details: r#"{"guest":true,"reason":"guest-reset"}"#.into(),
        }];
        handle_events(&reset, &tmp).unwrap();
        assert!(tmp.exists());
        let _ = std::fs::remove_file(&tmp);
    }
}
