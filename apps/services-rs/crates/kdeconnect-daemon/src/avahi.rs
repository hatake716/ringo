use futures_util::StreamExt;
use tokio::sync::mpsc;
use zbus::zvariant::OwnedObjectPath;
use zbus::MatchRule;

const AVAHI_DEST: &str = "org.freedesktop.Avahi";
const KDECONNECT_SERVICE_TYPE: &str = "_kdeconnect._udp";

pub fn spawn_avahi_discovery(
    self_id: String,
    device_name: String,
    device_type: String,
    tcp_port: u16,
    discovered_ip_tx: mpsc::UnboundedSender<String>,
) {
    tokio::spawn(async move {
        let Ok(sys_conn) = zbus::Connection::system().await else {
            return;
        };

        // 1. Announce _kdeconnect._udp service via Avahi EntryGroup
        if let Ok(eg_reply) = sys_conn
            .call_method(
                Some(AVAHI_DEST),
                "/",
                Some("org.freedesktop.Avahi.Server2"),
                "EntryGroupNew",
                &(),
            )
            .await
        {
            if let Ok(eg_path) = eg_reply.body().deserialize::<OwnedObjectPath>() {
                let txt: Vec<Vec<u8>> = vec![
                    format!("id={self_id}").into_bytes(),
                    format!("name={device_name}").into_bytes(),
                    format!("type={device_type}").into_bytes(),
                    "protocol=8".as_bytes().to_vec(),
                ];
                let added = sys_conn
                    .call_method(
                        Some(AVAHI_DEST),
                        eg_path.as_str(),
                        Some("org.freedesktop.Avahi.EntryGroup"),
                        "AddService",
                        &(
                            -1i32,
                            -1i32,
                            0u32,
                            self_id.as_str(),
                            KDECONNECT_SERVICE_TYPE,
                            "",
                            "",
                            tcp_port,
                            txt,
                        ),
                    )
                    .await
                    .is_ok();
                if added {
                    let _ = sys_conn
                        .call_method(
                            Some(AVAHI_DEST),
                            eg_path.as_str(),
                            Some("org.freedesktop.Avahi.EntryGroup"),
                            "Commit",
                            &(),
                        )
                        .await;
                }
            }
        }

        // 2. Browse _kdeconnect._udp peers
        let Ok(sb_reply) = sys_conn
            .call_method(
                Some(AVAHI_DEST),
                "/",
                Some("org.freedesktop.Avahi.Server2"),
                "ServiceBrowserPrepare",
                &(-1i32, -1i32, KDECONNECT_SERVICE_TYPE, "", 0u32),
            )
            .await
        else {
            return;
        };
        let Ok(sb_path) = sb_reply.body().deserialize::<OwnedObjectPath>() else {
            return;
        };

        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(AVAHI_DEST)
            .unwrap()
            .interface("org.freedesktop.Avahi.ServiceBrowser")
            .unwrap()
            .member("ItemNew")
            .unwrap()
            .path(sb_path.as_str())
            .unwrap()
            .build();

        let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &sys_conn, Some(64)).await
        else {
            return;
        };

        if sys_conn
            .call_method(
                Some(AVAHI_DEST),
                sb_path.as_str(),
                Some("org.freedesktop.Avahi.ServiceBrowser"),
                "Start",
                &(),
            )
            .await
            .is_err()
        {
            return;
        }

        while let Some(msg_res) = stream.next().await {
            let Ok(msg) = msg_res else {
                continue;
            };
            let Ok((iface, proto, name, svc_type, domain, _flags)) =
                msg.body()
                    .deserialize::<(i32, i32, String, String, String, u32)>()
            else {
                continue;
            };
            if name == self_id {
                continue;
            }
            let Ok(res) = sys_conn
                .call_method(
                    Some(AVAHI_DEST),
                    "/",
                    Some("org.freedesktop.Avahi.Server2"),
                    "ResolveService",
                    &(iface, proto, name, svc_type, domain, -1i32, 0u32),
                )
                .await
            else {
                continue;
            };
            if let Ok((
                _r_iface,
                _r_proto,
                _r_name,
                _r_type,
                _r_dom,
                _r_host,
                _r_aprotocol,
                address,
                _port,
                _txt,
                _flags,
            )) = res.body().deserialize::<(
                i32,
                i32,
                String,
                String,
                String,
                String,
                i32,
                String,
                u16,
                Vec<Vec<u8>>,
                u32,
            )>() {
                if !address.is_empty() {
                    let _ = discovered_ip_tx.send(address);
                }
            }
        }
    });
}
