//! End-to-end integration tests for `strata-agent-mcp`, `strata-agent-workspace`, and `strata-agent-askpass`.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const MCP_BIN: &str = env!("CARGO_BIN_EXE_strata-agent-mcp");
const WS_BIN: &str = env!("CARGO_BIN_EXE_strata-agent-workspace");
const ASKPASS_BIN: &str = env!("CARGO_BIN_EXE_strata-agent-askpass");

struct Client {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl Client {
    fn spawn(workspace: &Path) -> Self {
        let mut child = Command::new(MCP_BIN)
            .env("STRATA_AGENT_WORKSPACE", workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn strata-agent-mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, msg: &Value) {
        let s = serde_json::to_string(msg).unwrap();
        writeln!(self.stdin, "{s}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn send_raw(&mut self, raw: &str) {
        self.stdin.write_all(raw.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF waiting for MCP response");
        serde_json::from_str(&line).unwrap()
    }
}

#[test]
fn protocol_handshake_tools_errors_and_metadata_override() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("ws");
    let selected = tmp.path().join("selected");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&selected).unwrap();

    let mut c = Client::spawn(&root);
    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-06-18" }
    }));
    let init = c.recv();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "strata-workspace");
    assert_eq!(init["result"]["serverInfo"]["version"], "2.1.0");

    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    c.send(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let tools = c.recv();
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 7);

    // UTF-8 file write
    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "write_file",
            "arguments": { "path": "日本語.txt", "content": "保存確認" }
        }
    }));
    assert_eq!(c.recv()["result"]["isError"], false);
    assert_eq!(fs::read_to_string(root.join("日本語.txt")).unwrap(), "保存確認");

    // Missing file returns isError=true
    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": { "name": "read_file", "arguments": { "path": root.join("missing") } }
    }));
    assert_eq!(c.recv()["result"]["isError"], true);

    // Unknown method -32601 & bad JSON -32700
    c.send(&json!({ "jsonrpc": "2.0", "id": 5, "method": "unknown_method" }));
    assert_eq!(c.recv()["error"]["code"], -32601);

    c.send_raw("not-json\n");
    assert_eq!(c.recv()["error"]["code"], -32700);

    // Invalid per-call metadata must fail without writing to default root
    for (rid, meta) in [
        (20, Value::Null),
        (21, json!([])),
        (22, json!({"strata/workspace": "relative"})),
        (23, json!({"strata/workspace": root.join("missing")})),
        (24, json!({"strata/workspace": 123})),
    ] {
        c.send(&json!({
            "jsonrpc": "2.0",
            "id": rid,
            "method": "tools/call",
            "params": {
                "name": "write_file",
                "arguments": { "path": "must-not-write", "content": "bad" },
                "_meta": meta,
            }
        }));
        assert_eq!(c.recv()["result"]["isError"], true);
    }
    assert!(!root.join("must-not-write").exists());

    // Valid per-call metadata writes to selected workspace while preserving default
    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 30,
        "method": "tools/call",
        "params": {
            "name": "write_file",
            "arguments": { "path": "chosen.txt", "content": "good" },
            "_meta": { "strata/workspace": selected }
        }
    }));
    assert_eq!(c.recv()["result"]["isError"], false);
    assert_eq!(fs::read_to_string(selected.join("chosen.txt")).unwrap(), "good");

    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 31,
        "method": "tools/call",
        "params": { "name": "workspace_info" }
    }));
    let info_txt = c.recv()["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    let info: Value = serde_json::from_str(&info_txt).unwrap();
    assert_eq!(info["workspace"], root.to_string_lossy().as_ref());

    drop(c.stdin);
    let status = c.child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn loopback_network_timeout_and_cancel_reaps_detached_descendants() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("ws");
    fs::create_dir_all(&root).unwrap();

    let mut c = Client::spawn(&root);

    // Loopback network test
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let _ = s.write_all(b"strata-network-fixture");
        }
    });
    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": {
            "name": "run_command",
            "arguments": {
                "command": format!(
                    "exec 3<>/dev/tcp/127.0.0.1/{}; cat <&3",
                    addr.port()
                )
            }
        }
    }));
    let net_res = c.recv();
    srv.join().unwrap();
    let net_body: Value = serde_json::from_str(net_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(net_body["output"].as_str().unwrap().trim(), "strata-network-fixture");

    // Detached background orphan reaper test via timeout
    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {
            "name": "run_command",
            "arguments": {
                "command": "(sleep 0.8; touch escaped) </dev/null >/dev/null 2>&1 & sleep 10",
                "timeout_seconds": 0.2
            }
        }
    }));
    let to_res = c.recv();
    let to_body: Value = serde_json::from_str(to_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(to_body["timed_out"], true);
    thread::sleep(Duration::from_millis(900));
    assert!(!root.join("escaped").exists(), "detached grandchild survived timeout!");

    // Cancellation while running
    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "tools/call",
        "params": {
            "name": "run_command",
            "arguments": {
                "command": "touch started; (sleep 1.5; touch late) </dev/null >/dev/null 2>&1 & sleep 10"
            }
        }
    }));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !root.join("started").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(root.join("started").exists());

    c.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 12 }
    }));
    let cancel_res = c.recv();
    assert_eq!(cancel_res["result"]["isError"], true);
    let cancel_body: Value = serde_json::from_str(cancel_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cancel_body["cancelled"], true);
    thread::sleep(Duration::from_millis(1600));
    assert!(!root.join("late").exists(), "detached child survived cancel!");

    // Test external directory listing and search via symlink
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let ext_file = outside.join("fixture.txt");
    fs::write(&ext_file, "external fixture\n").unwrap();
    symlink(&outside, root.join("linked")).unwrap();

    c.send(&json!({
        "jsonrpc": "2.0",
        "id": 13,
        "method": "tools/call",
        "params": { "name": "list_files", "arguments": { "path": "linked" } }
    }));
    let list_res = c.recv();
    let list_body: Value = serde_json::from_str(list_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(list_body["entries"][0]["path"], ext_file.to_string_lossy().as_ref());

    drop(c.stdin);
    assert!(c.child.wait().unwrap().success());
}

#[test]
fn configure_workspace_and_askpass_display_checks() {
    let tmp = TempDir::new().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let target = tmp.path().join("target_ws");
    fs::create_dir_all(&target).unwrap();

    let out = Command::new(WS_BIN)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .arg(&target)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        fs::canonicalize(&target).unwrap().to_string_lossy()
    );

    let out_read = Command::new(WS_BIN)
        .env("XDG_CONFIG_HOME", &cfg_home)
        .output()
        .unwrap();
    assert!(out_read.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_read.stdout).trim(),
        fs::canonicalize(&target).unwrap().to_string_lossy()
    );

    // Askpass requires DISPLAY or WAYLAND_DISPLAY
    let no_disp = Command::new(ASKPASS_BIN)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    assert!(!no_disp.status.success());

    // Askpass clears GTK/LD env vars and sets GSK_RENDERER=cairo
    let fake_zen = tmp.path().join("fake-zenity.sh");
    fs::write(
        &fake_zen,
        "#!/bin/sh\necho \"GSK=$GSK_RENDERER LD=${LD_LIBRARY_PATH:-unset} $*\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake_zen, fs::Permissions::from_mode(0o755)).unwrap();

    let with_disp = Command::new(ASKPASS_BIN)
        .env("DISPLAY", ":0")
        .env("LD_LIBRARY_PATH", "/bad/lib")
        .env("STRATA_ZENITY_BIN", &fake_zen)
        .output()
        .unwrap();
    assert!(with_disp.status.success());
    let stdout = String::from_utf8_lossy(&with_disp.stdout);
    assert!(stdout.contains("GSK=cairo"), "{stdout}");
    assert!(stdout.contains("LD=unset"), "{stdout}");
    assert!(stdout.contains("--password"), "{stdout}");
}
