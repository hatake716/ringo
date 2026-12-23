use std::collections::HashMap;
use std::env;
use std::path::Path;
use url::Url;
use zbus::Connection;

const BUS_NAME: &str = "org.kde.kdeconnect";
const DAEMON_PATH: &str = "/modules/kdeconnect";
const DAEMON_IFACE: &str = "org.kde.kdeconnect.daemon";
const DEVICE_IFACE: &str = "org.kde.kdeconnect.device";
const VERSION_STR: &str = "kdeconnect-cli 26.08.3";

#[derive(Default)]
struct Args {
    list_devices: bool,
    list_available: bool,
    id_only: bool,
    name_only: bool,
    id_name_only: bool,
    device_id: Option<String>,
    device_name: Option<String>,
    pair: bool,
    unpair: bool,
    ring: bool,
    ping: bool,
    ping_msg: Option<String>,
    share: Option<String>,
    share_text: Option<String>,
    send_clipboard: bool,
    list_notifications: bool,
    refresh: bool,
    encryption_info: bool,
    my_id: bool,
}

fn print_help() {
    println!(
        "\
Usage: kdeconnect-cli [options]
  -l, --list-devices            List all devices
  -a, --list-available          List available (paired and reachable) devices
      --id-only                 Print only device id
      --name-only               Print only device name
      --id-name-only            Print device id and name
  -d, --device <id>             Target device ID
  -n, --name <name>             Target device name
      --pair                    Request pairing
      --unpair                  Stop pairing
      --ring                    Find device by making it ring
      --ping                    Send a ping
      --ping-msg <message>      Send a ping with message
      --share <path|url>        Share a file or URL
      --share-text <text>       Share text
      --send-clipboard          Send current clipboard
      --list-notifications      Display notifications on device
      --refresh                 Search for devices in the network
      --encryption-info         Show encryption info
      --my-id                   Print own device ID
  -v, --version                 Show version
  -h, --help                    Show help"
    );
}

#[tokio::main]
async fn main() {
    let raw: Vec<String> = env::args().skip(1).collect();
    let mut args = Args::default();
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "-v" | "--version" => {
                println!("{VERSION_STR}");
                return;
            }
            "-l" | "--list-devices" => args.list_devices = true,
            "-a" | "--list-available" => args.list_available = true,
            "--id-only" => args.id_only = true,
            "--name-only" => args.name_only = true,
            "--id-name-only" => args.id_name_only = true,
            "-d" | "--device" => {
                i += 1;
                args.device_id = raw.get(i).cloned();
            }
            "-n" | "--name" => {
                i += 1;
                args.device_name = raw.get(i).cloned();
            }
            "--pair" => args.pair = true,
            "--unpair" => args.unpair = true,
            "--ring" => args.ring = true,
            "--ping" => args.ping = true,
            "--ping-msg" => {
                i += 1;
                args.ping_msg = raw.get(i).cloned();
            }
            "--share" => {
                i += 1;
                args.share = raw.get(i).cloned();
            }
            "--share-text" => {
                i += 1;
                args.share_text = raw.get(i).cloned();
            }
            "--send-clipboard" => args.send_clipboard = true,
            "--list-notifications" => args.list_notifications = true,
            "--refresh" => args.refresh = true,
            "--encryption-info" => args.encryption_info = true,
            "--my-id" => args.my_id = true,
            other => {
                eprintln!("Unknown option: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let conn = match Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("D-Bus error: {e}");
            std::process::exit(1);
        }
    };

    if args.my_id {
        match call_daemon::<(), String>(&conn, "selfId", &()).await {
            Ok(id) => {
                println!("{id}");
                return;
            }
            Err(e) => die(&e),
        }
    }

    if args.refresh {
        if let Err(e) = call_daemon::<(), ()>(&conn, "forceOnNetworkChange", &()).await {
            die(&e);
        }
        if !args.list_devices && !args.list_available {
            return;
        }
    }

    if args.list_devices || args.list_available {
        let only_paired = args.list_available;
        let only_reachable = args.list_available;
        let ids: Vec<String> = match call_daemon(&conn, "devices", &(only_reachable, only_paired)).await {
            Ok(v) => v,
            Err(e) => die(&e),
        };
        let names: HashMap<String, String> =
            call_daemon(&conn, "deviceNames", &(only_reachable, only_paired))
                .await
                .unwrap_or_default();
        for id in &ids {
            let name = names.get(id).cloned().unwrap_or_else(|| id.clone());
            if args.id_only {
                println!("{id}");
            } else if args.name_only {
                println!("{name}");
            } else if args.id_name_only {
                println!("{id} {name}");
            } else {
                let path = format!("{DAEMON_PATH}/devices/{id}");
                let paired = get_bool_prop(&conn, &path, DEVICE_IFACE, "isPaired").await;
                let reachable = get_bool_prop(&conn, &path, DEVICE_IFACE, "isReachable").await;
                let state = match (paired, reachable) {
                    (true, true) => " (paired and reachable)",
                    (true, false) => " (paired)",
                    (false, true) => " (reachable)",
                    (false, false) => "",
                };
                println!("- {name}: {id}{state}");
            }
        }
        if !args.id_only && !args.name_only && !args.id_name_only {
            println!(
                "{} device{} found",
                ids.len(),
                if ids.len() == 1 { "" } else { "s" }
            );
        }
        return;
    }

    let device_id = resolve_device(&conn, &args).await;
    let dev_path = format!("{DAEMON_PATH}/devices/{device_id}");

    if args.pair {
        let requested = get_bool_prop(&conn, &dev_path, DEVICE_IFACE, "isPairRequestedByPeer").await;
        let method = if requested {
            "acceptPairing"
        } else {
            "requestPairing"
        };
        if let Err(e) = call_void(&conn, &dev_path, DEVICE_IFACE, method, &()).await {
            die(&e);
        }
    } else if args.unpair {
        if let Err(e) = call_void(&conn, &dev_path, DEVICE_IFACE, "unpair", &()).await {
            die(&e);
        }
    } else if args.ring {
        if let Err(e) = call_void(
            &conn,
            &format!("{dev_path}/findmyphone"),
            "org.kde.kdeconnect.device.findmyphone",
            "ring",
            &(),
        )
        .await
        {
            die(&e);
        }
    } else if let Some(msg) = args.ping_msg {
        let p = format!("{dev_path}/ping");
        if call_void(
            &conn,
            &p,
            "org.kde.kdeconnect.device.ping",
            "sendPingMessage",
            &(msg,),
        )
        .await
        .is_err()
        {
            if let Err(e) = call_void(&conn, &p, "org.kde.kdeconnect.device.ping", "sendPing", &()).await {
                die(&e);
            }
        }
    } else if args.ping {
        if let Err(e) = call_void(
            &conn,
            &format!("{dev_path}/ping"),
            "org.kde.kdeconnect.device.ping",
            "sendPing",
            &(),
        )
        .await
        {
            die(&e);
        }
    } else if let Some(target) = args.share {
        let url_str = if target.contains("://") {
            target
        } else {
            let abs = std::fs::canonicalize(Path::new(&target))
                .unwrap_or_else(|_| Path::new(&target).to_path_buf());
            Url::from_file_path(&abs)
                .map(|u| u.to_string())
                .unwrap_or(target)
        };
        if let Err(e) = call_void(
            &conn,
            &format!("{dev_path}/share"),
            "org.kde.kdeconnect.device.share",
            "shareUrl",
            &(url_str,),
        )
        .await
        {
            die(&e);
        }
    } else if let Some(text) = args.share_text {
        if let Err(e) = call_void(
            &conn,
            &format!("{dev_path}/share"),
            "org.kde.kdeconnect.device.share",
            "shareText",
            &(text,),
        )
        .await
        {
            die(&e);
        }
    } else if args.send_clipboard {
        if let Err(e) = call_void(
            &conn,
            &format!("{dev_path}/clipboard"),
            "org.kde.kdeconnect.device.clipboard",
            "sendClipboard",
            &(),
        )
        .await
        {
            die(&e);
        }
    } else if args.list_notifications {
        let nids: Vec<String> = match call_ret(
            &conn,
            &format!("{dev_path}/notifications"),
            "org.kde.kdeconnect.device.notifications",
            "activeNotifications",
            &(),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => die(&e),
        };
        for nid in nids {
            let np = format!("{dev_path}/notifications/{nid}");
            let app = get_str_prop(
                &conn,
                &np,
                "org.kde.kdeconnect.device.notifications.notification",
                "appName",
            )
            .await;
            let title = get_str_prop(
                &conn,
                &np,
                "org.kde.kdeconnect.device.notifications.notification",
                "title",
            )
            .await;
            let text = get_str_prop(
                &conn,
                &np,
                "org.kde.kdeconnect.device.notifications.notification",
                "text",
            )
            .await;
            println!("- {nid}: {app}: {title} {text}");
        }
    } else if args.encryption_info {
        let info: String = match call_ret(&conn, &dev_path, DEVICE_IFACE, "encryptionInfo", &()).await
        {
            Ok(s) => s,
            Err(e) => die(&e),
        };
        println!("{info}");
    } else {
        print_help();
    }
}

async fn resolve_device(conn: &Connection, args: &Args) -> String {
    if let Some(id) = &args.device_id {
        return id.clone();
    }
    if let Some(name) = &args.device_name {
        match call_daemon::<(&str,), String>(conn, "deviceIdByName", &(name.as_str(),)).await {
            Ok(id) if !id.is_empty() => return id,
            Ok(_) => die(&format!("No device found with name: {name}")),
            Err(e) => die(&e),
        }
    }
    let ids: Vec<String> = match call_daemon(conn, "devices", &(true, false)).await {
        Ok(v) => v,
        Err(e) => die(&e),
    };
    if ids.len() == 1 {
        return ids[0].clone();
    }
    if ids.is_empty() {
        die("No reachable devices found. Use -d <device_id>.");
    } else {
        die("Multiple devices reachable. Specify -d <device_id> or -n <name>.");
    }
}

async fn call_daemon<A: serde::ser::Serialize + zbus::zvariant::DynamicType, R: zbus::zvariant::Type + serde::de::DeserializeOwned>(
    conn: &Connection,
    method: &str,
    args: &A,
) -> Result<R, String> {
    call_ret(conn, DAEMON_PATH, DAEMON_IFACE, method, args).await
}

async fn call_ret<A: serde::ser::Serialize + zbus::zvariant::DynamicType, R: zbus::zvariant::Type + serde::de::DeserializeOwned>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    args: &A,
) -> Result<R, String> {
    let msg = conn
        .call_method(Some(BUS_NAME), path, Some(iface), method, args)
        .await
        .map_err(|e| format!("{method}: {e}"))?;
    let body = msg.body();
    body.deserialize::<R>()
        .map_err(|e| format!("{method} decode: {e}"))
}

async fn call_void<A: serde::ser::Serialize + zbus::zvariant::DynamicType>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    args: &A,
) -> Result<(), String> {
    conn.call_method(Some(BUS_NAME), path, Some(iface), method, args)
        .await
        .map(|_| ())
        .map_err(|e| format!("{method}: {e}"))
}

async fn get_bool_prop(conn: &Connection, path: &str, iface: &str, prop: &str) -> bool {
    let Ok(msg) = conn
        .call_method(
            Some(BUS_NAME),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, prop),
        )
        .await
    else {
        return false;
    };
    let Ok(val) = msg.body().deserialize::<zbus::zvariant::OwnedValue>() else {
        return false;
    };
    bool::try_from(val).unwrap_or(false)
}

async fn get_str_prop(conn: &Connection, path: &str, iface: &str, prop: &str) -> String {
    let Ok(msg) = conn
        .call_method(
            Some(BUS_NAME),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, prop),
        )
        .await
    else {
        return String::new();
    };
    let Ok(val) = msg.body().deserialize::<zbus::zvariant::OwnedValue>() else {
        return String::new();
    };
    String::try_from(val).unwrap_or_default()
}

fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}
