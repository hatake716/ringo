//! Spotify Soloist 公式再生バイナリの NIX_LD ラッパー (`pkgs/cliamp-support/soloist-tools.nix` の Rust 置換)。
//! `--pair` 時は LAN ペアリング用に固定ポート TCP ブリッジ + Avahi 公開も監督する。

use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{self, Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_PAIR_BRIDGE_PORT: u16 = 57621;
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn soloist_data_home() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_DATA_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local").join("share")
}

fn resolve_soloist_binary() -> PathBuf {
    if let Ok(override_path) = env::var("SOLOIST_BIN_OVERRIDE") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    soloist_data_home()
        .join("cliamp-music")
        .join("soloist")
        .join("soloist")
}

fn resolve_avahi_publish_bin() -> OsString {
    if let Some(val) = env::var_os("SOLOIST_AVAHI_PUBLISH_BIN") {
        if !val.is_empty() {
            return val;
        }
    }
    if let Some(val) = option_env!("SOLOIST_AVAHI_PUBLISH_BIN") {
        if !val.is_empty() {
            return OsString::from(val);
        }
    }
    OsString::from("avahi-publish-service")
}

fn configured_bridge_port() -> Option<u16> {
    match env::var("SOLOIST_PAIR_BRIDGE_PORT") {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(DEFAULT_PAIR_BRIDGE_PORT)
            } else if trimmed.eq_ignore_ascii_case("off") {
                None
            } else {
                trimmed.parse::<u16>().ok()
            }
        }
        Err(_) => Some(DEFAULT_PAIR_BRIDGE_PORT),
    }
}

fn is_executable(path: &PathBuf) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

fn normalize_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter()
        .map(|arg| match arg.to_str() {
            Some("--session-dir") => OsString::from("--data-dir"),
            Some("set-key") => OsString::from("setup-api-key"),
            Some("pair") => OsString::from("--pair"),
            _ => arg,
        })
        .collect()
}

fn parse_proc_net_tcp_listen_ports(contents: &str, socket_inodes: &HashSet<u64>) -> Vec<u16> {
    let mut ports = Vec::new();
    for line in contents.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        // State 0A = TCP_LISTEN
        if fields[3] != "0A" {
            continue;
        }
        let Ok(inode) = fields[9].parse::<u64>() else {
            continue;
        };
        if !socket_inodes.contains(&inode) {
            continue;
        }
        let Some((_, port_hex)) = fields[1].rsplit_once(':') else {
            continue;
        };
        if let Ok(port) = u16::from_str_radix(port_hex, 16) {
            if port > 0 && !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

fn find_listening_tcp_ports(pid: u32) -> Vec<u16> {
    let fd_dir = format!("/proc/{pid}/fd");
    let Ok(entries) = fs::read_dir(&fd_dir) else {
        return Vec::new();
    };
    let mut inodes = HashSet::new();
    for entry in entries.flatten() {
        let Ok(target) = fs::read_link(entry.path()) else {
            continue;
        };
        let Some(s) = target.to_str() else {
            continue;
        };
        if let Some(rest) = s.strip_prefix("socket:[") {
            if let Some(num_str) = rest.strip_suffix(']') {
                if let Ok(inode) = num_str.parse::<u64>() {
                    inodes.insert(inode);
                }
            }
        }
    }
    if inodes.is_empty() {
        return Vec::new();
    }

    let mut ports = Vec::new();
    for path in [format!("/proc/{pid}/net/tcp"), format!("/proc/{pid}/net/tcp6")] {
        if let Ok(contents) = fs::read_to_string(&path) {
            for port in parse_proc_net_tcp_listen_ports(&contents, &inodes) {
                if !ports.contains(&port) {
                    ports.push(port);
                }
            }
        }
    }
    ports
}

fn probe_zeroconf_get_info(port: u16) -> Option<String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));

    let req = format!(
        "GET /zc?action=getInfo HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;

    let mut buf = Vec::with_capacity(2048);
    let _ = stream.read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .or_else(|| raw.split_once("\n\n"))?;
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains("200") {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    let has_status = val["status"].as_i64() == Some(101);
    let device_id = val["deviceID"].as_str().unwrap_or("").trim().to_string();
    let remote_name = val["remoteName"].as_str().unwrap_or("").trim();
    if has_status || !device_id.is_empty() || !remote_name.is_empty() {
        Some(device_id)
    } else {
        None
    }
}

fn discover_zeroconf_endpoint(pid: u32) -> Option<(u16, String)> {
    for port in find_listening_tcp_ports(pid) {
        if let Some(device_id) = probe_zeroconf_get_info(port) {
            return Some((port, device_id));
        }
    }
    None
}

fn bind_dual_stack_listener(port: u16) -> io::Result<TcpListener> {
    unsafe {
        let fd: RawFd = libc::socket(
            libc::AF_INET6,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
        );
        if fd >= 0 {
            let yes: libc::c_int = 1;
            let no: libc::c_int = 0;
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                &yes as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            let _ = libc::setsockopt(
                fd,
                libc::IPPROTO_IPV6,
                libc::IPV6_V6ONLY,
                &no as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            let mut addr: libc::sockaddr_in6 = std::mem::zeroed();
            addr.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            addr.sin6_port = port.to_be();
            addr.sin6_addr = libc::in6_addr { s6_addr: [0; 16] };
            if libc::bind(
                fd,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
            ) == 0
                && libc::listen(fd, 32) == 0
            {
                return Ok(TcpListener::from_raw_fd(fd));
            }
            libc::close(fd);
        }
    }
    TcpListener::bind(("0.0.0.0", port))
}

fn copy_with_stop(
    mut src: TcpStream,
    mut dst: TcpStream,
    stop: &AtomicBool,
    peer_done: &AtomicBool,
) {
    let _ = src.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = dst.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buf = [0u8; 8192];
    loop {
        if stop.load(Ordering::SeqCst) || peer_done.load(Ordering::SeqCst) {
            break;
        }
        match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if dst.write_all(&buf[..n]).is_err() {
                    break;
                }
                let _ = dst.flush();
            }
            Err(ref e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
    let _ = dst.shutdown(Shutdown::Write);
}

fn relay_tcp_connection(client: TcpStream, target_port: u16, stop: Arc<AtomicBool>) {
    let _ = client.set_nonblocking(false);
    let addr = SocketAddr::from(([127, 0, 0, 1], target_port));
    let Ok(upstream) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) else {
        return;
    };
    let _ = upstream.set_nonblocking(false);

    let Ok(client_r) = client.try_clone() else {
        return;
    };
    let client_w = client;
    let Ok(up_r) = upstream.try_clone() else {
        return;
    };
    let up_w = upstream;

    let peer_done = Arc::new(AtomicBool::new(false));
    let stop_b = Arc::clone(&stop);
    let done_b = Arc::clone(&peer_done);
    let up_to_client = thread::spawn(move || {
        copy_with_stop(up_r, client_w, &stop_b, &done_b);
        done_b.store(true, Ordering::SeqCst);
    });

    let done_a = Arc::new(AtomicBool::new(false));
    copy_with_stop(client_r, up_w, &stop, &done_a);
    peer_done.store(true, Ordering::SeqCst);
    let _ = up_to_client.join();
}

fn start_pair_proxy(
    listener: TcpListener,
    target_port: u16,
    stop: Arc<AtomicBool>,
) -> io::Result<thread::JoinHandle<()>> {
    listener.set_nonblocking(true)?;
    Ok(thread::spawn(move || {
        let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    workers.retain(|h| !h.is_finished());
                    let stop_c = Arc::clone(&stop);
                    workers.push(thread::spawn(move || {
                        relay_tcp_connection(stream, target_port, stop_c);
                    }));
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
        for h in workers {
            let _ = h.join();
        }
    }))
}

fn make_avahi_service_name(device_id: &str) -> String {
    let clean: String = device_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(8)
        .collect();
    if clean.is_empty() {
        "RingoMusic-Soloist".to_string()
    } else {
        format!("RingoMusic-{clean}")
    }
}

fn spawn_avahi_publish(bridge_port: u16, device_id: &str) -> Option<Child> {
    let avahi_bin = resolve_avahi_publish_bin();
    let service_name = make_avahi_service_name(device_id);
    let mut cmd = Command::new(&avahi_bin);
    cmd.args([
        "-s",
        &service_name,
        "_spotify-connect._tcp",
        &bridge_port.to_string(),
        "CPath=/zc",
        "VERSION=1.0",
        "Stack=SP",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(child) => Some(child),
        Err(err) => {
            eprintln!(
                "cliamp-music-soloist: {} の起動に失敗しました ({err}); Soloist 標準広告のみで続行します",
                avahi_bin.to_string_lossy()
            );
            None
        }
    }
}

fn terminate_child(child: &mut Child) -> Option<ExitStatus> {
    if let Ok(Some(st)) = child.try_wait() {
        return Some(st);
    }
    let pid = child.id() as libc::pid_t;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if let Ok(Some(st)) = child.try_wait() {
            return Some(st);
        }
        thread::sleep(Duration::from_millis(40));
    }
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    child.wait().ok()
}

fn run_pair_bridge(bin: &PathBuf, normalized: &[OsString]) -> i32 {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
    }

    let mut cmd = Command::new(bin);
    cmd.args(normalized);
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut soloist_child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("cliamp-music-soloist: {} の起動に失敗しました: {err}", bin.display());
            return 127;
        }
    };
    let soloist_pid = soloist_child.id();

    let bridge_port_cfg = configured_bridge_port();
    let mut bridge_started = bridge_port_cfg.is_none();
    let proxy_stop = Arc::new(AtomicBool::new(false));
    let mut proxy_handle: Option<thread::JoinHandle<()>> = None;
    let mut avahi_child: Option<Child> = None;

    let mut child_status: Option<ExitStatus> = None;
    loop {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            break;
        }
        match soloist_child.try_wait() {
            Ok(Some(st)) => {
                child_status = Some(st);
                break;
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("cliamp-music-soloist: プロセス待機に失敗しました: {err}");
                break;
            }
        }

        if !bridge_started {
            if let Some(target_port) = bridge_port_cfg {
                if let Some((soloist_port, device_id)) = discover_zeroconf_endpoint(soloist_pid) {
                    match bind_dual_stack_listener(target_port) {
                        Ok(listener) => {
                            let actual_port = listener
                                .local_addr()
                                .map(|a| a.port())
                                .unwrap_or(target_port);
                            match start_pair_proxy(listener, soloist_port, Arc::clone(&proxy_stop)) {
                                Ok(handle) => {
                                    proxy_handle = Some(handle);
                                    avahi_child = spawn_avahi_publish(actual_port, &device_id);
                                }
                                Err(err) => {
                                    eprintln!("cliamp-music-soloist: ペアリングブリッジ開始失敗: {err}");
                                }
                            }
                        }
                        Err(err) => {
                            eprintln!(
                                "cliamp-music-soloist: ポート {target_port} でペアリングブリッジを開けません ({err})"
                            );
                        }
                    }
                    bridge_started = true;
                }
            } else {
                bridge_started = true;
            }
        }

        thread::sleep(Duration::from_millis(100));
    }

    if child_status.is_none() {
        child_status = terminate_child(&mut soloist_child);
    }
    if let Some(mut av) = avahi_child.take() {
        let _ = terminate_child(&mut av);
    }
    proxy_stop.store(true, Ordering::SeqCst);
    if let Some(handle) = proxy_handle.take() {
        let _ = handle.join();
    }

    if STOP_REQUESTED.load(Ordering::SeqCst) {
        return 143;
    }
    child_status.and_then(|s| s.code()).unwrap_or(1)
}

fn main() {
    // 資格情報や一時ファイルが他ユーザーから読めないように制限する。
    unsafe {
        libc::umask(0o077);
    }

    let bin = resolve_soloist_binary();
    if !is_executable(&bin) {
        eprintln!("Spotify Soloist がまだ入っていません。ミュージックの設定からセットアップしてください。");
        process::exit(127);
    }

    let keep_env = env::var_os("SOLOIST_WRAPPER_KEEP_ENV").is_some_and(|v| v == "1");
    if !keep_env {
        // programs.nix-ld がシステム全体の NIX_LD_LIBRARY_PATH を設定しているため、
        // 既存の値を維持すると pipewire/pulse が見つからず再生に失敗する。必ず上書きする。
        if let Some(nix_ld) = option_env!("SOLOIST_NIX_LD") {
            if !nix_ld.is_empty() {
                env::set_var("NIX_LD", nix_ld);
            }
        }
        if let Some(lib_path) = option_env!("SOLOIST_NIX_LD_LIBRARY_PATH") {
            if !lib_path.is_empty() {
                env::set_var("NIX_LD_LIBRARY_PATH", lib_path);
            }
        }
        if env::var_os("SSL_CERT_FILE").is_none() {
            if let Some(cert) = option_env!("SOLOIST_SSL_CERT_FILE") {
                if !cert.is_empty() {
                    env::set_var("SSL_CERT_FILE", cert);
                }
            }
        }
    }

    let normalized = normalize_args(env::args_os().skip(1));
    let is_pair = normalized.iter().any(|a| a == "--pair" || a == "-p");
    if is_pair {
        process::exit(run_pair_bridge(&bin, &normalized));
    }

    let err = Command::new(&bin).args(&normalized).exec();
    eprintln!("cliamp-music-soloist: {} の起動に失敗しました: {err}", bin.display());
    process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    #[test]
    fn normalizes_legacy_setup_arguments() {
        let out = normalize_args([
            OsString::from("--session-dir"),
            OsString::from("/tmp/s"),
            OsString::from("set-key"),
        ]);
        assert_eq!(out, vec!["--data-dir", "/tmp/s", "setup-api-key"]);

        let pair = normalize_args([
            OsString::from("--session-dir"),
            OsString::from("/tmp/s"),
            OsString::from("pair"),
            OsString::from("--device-name"),
            OsString::from("ミュージック"),
        ]);
        assert_eq!(
            pair,
            vec!["--data-dir", "/tmp/s", "--pair", "--device-name", "ミュージック"]
        );
    }

    #[test]
    fn parses_listening_tcp_ports_for_matching_inodes() {
        let sample = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:8E51 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 619884 1 0000000000000000 100 0 0 10 0
   1: 0100007F:9999 00000000:0000 01 00000000:00000000 00:00000000 00000000  1000        0 619885 1 0000000000000000 100 0 0 10 0
   2: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 999999 1 0000000000000000 100 0 0 10 0
";
        let mut inodes = HashSet::new();
        inodes.insert(619884);
        inodes.insert(619885); // state is 01 (established), not 0A (listen)
        let ports = parse_proc_net_tcp_listen_ports(sample, &inodes);
        assert_eq!(ports, vec![0x8E51]); // 36433
        assert_eq!(make_avahi_service_name("4dfcbdcd-d750-4edf"), "RingoMusic-4dfcbdcd");
        assert_eq!(make_avahi_service_name("!!!"), "RingoMusic-Soloist");
    }

    #[test]
    fn probes_zeroconf_and_relays_traffic_over_dual_stack_bridge() {
        let mock_soloist = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let target_port = mock_soloist.local_addr().unwrap().port();
        let server_handle = thread::spawn(move || {
            for _ in 0..2 {
                let (mut conn, _) = mock_soloist.accept().unwrap();
                let mut reader = std::io::BufReader::new(conn.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                let body = r#"{"status":101,"deviceID":"4dfcbdcd-test","remoteName":"ミュージック"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                conn.write_all(resp.as_bytes()).unwrap();
            }
        });

        assert_eq!(
            probe_zeroconf_get_info(target_port),
            Some("4dfcbdcd-test".to_string())
        );

        let bridge_listener = bind_dual_stack_listener(0).unwrap();
        let bridge_port = bridge_listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let proxy = start_pair_proxy(bridge_listener, target_port, Arc::clone(&stop)).unwrap();

        let mut client = TcpStream::connect(("127.0.0.1", bridge_port)).unwrap();
        client
            .write_all(b"GET /zc?action=getInfo HTTP/1.1\r\nHost: ringo.local\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.contains("200 OK"));
        assert!(response.contains("4dfcbdcd-test"));

        stop.store(true, Ordering::SeqCst);
        proxy.join().unwrap();
        server_handle.join().unwrap();
    }
}
