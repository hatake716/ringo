//! End-to-end stdio protocol and mock-HTTP tests for the Rust `mcp-nixos` binary.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::thread;

const BIN: &str = env!("CARGO_BIN_EXE_mcp-nixos");

fn start_mock_http(
    routes: Vec<(&'static str, &'static str, u16, String)>,
) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected = routes.len();
    let handle = thread::spawn(move || {
        for _ in 0..expected {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            let mut matched: Option<(u16, &str)> = None;
            for (method, prefix, code, body) in &routes {
                if first.starts_with(method) && first.contains(prefix) {
                    matched = Some((*code, body.as_str()));
                    break;
                }
            }
            let (status, body) = matched.unwrap_or((404, "{}"));
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (port, handle)
}

#[test]
fn stdio_newline_and_mock_sources_roundtrip() {
    let (es_port, es_handle) = start_mock_http(vec![
        (
            "GET",
            "/_cat/aliases",
            200,
            r#"[{"alias":"latest-50-nixos-unstable"},{"alias":"latest-50-nixos-26.05"}]"#.to_string(),
        ),
        ("POST", "/latest-50-nixos-unstable/_count", 200, r#"{"count":123456}"#.to_string()),
        ("POST", "/latest-50-nixos-26.05/_count", 200, r#"{"count":120000}"#.to_string()),
        (
            "POST",
            "/latest-50-nixos-unstable/_search",
            200,
            r#"{"hits":{"hits":[{"_source":{"package_attr_name":"ripgrep","package_pname":"ripgrep","package_pversion":"14.1.1","package_description":"fast grep"}}]}}"#.to_string(),
        ),
    ]);
    let (nh_port, nh_handle) = start_mock_http(vec![(
        "GET",
        "/v1/pkg?name=ripgrep",
        200,
        r#"[{"version":"14.1.1","last_updated":"2026-01-01T00:00:00Z","commit_hash":"0123456789abcdef0123456789abcdef01234567","systems":{"x86_64-linux":{"attr_paths":["ripgrep"]}}}]"#.to_string(),
    )]);

    let mut child = Command::new(BIN)
        .env("MCP_NIXOS_API", format!("http://127.0.0.1:{es_port}"))
        .env("MCP_NIXHUB_API", format!("http://127.0.0.1:{nh_port}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "nix", "arguments": {"action": "channels"}}})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "nix", "arguments": {"action": "search", "query": "ripgrep"}}})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "nix_versions", "arguments": {"package": "ripgrep", "version": "14.1.1"}}})
    )
    .unwrap();
    stdin.flush().unwrap();
    drop(stdin);

    let mut lines = Vec::new();
    let mut line = String::new();
    while stdout.read_line(&mut line).unwrap() > 0 {
        let v: Value = serde_json::from_str(&line).unwrap();
        lines.push(v);
        line.clear();
    }

    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "mcp-nixos");
    assert_eq!(lines[0]["result"]["serverInfo"]["version"], "3.0.2");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 2);

    let ch_txt = lines[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ch_txt.contains("unstable -> latest-50-nixos-unstable"), "{ch_txt}");
    assert!(ch_txt.contains("123,456 documents"), "{ch_txt}");

    let search_txt = lines[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(search_txt.contains("ripgrep (14.1.1)"), "{search_txt}");

    let ver_txt = lines[4]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ver_txt.contains("0123456789abcdef0123456789abcdef01234567"), "{ver_txt}");

    assert!(child.wait().unwrap().success());
    es_handle.join().unwrap();
    nh_handle.join().unwrap();
}

#[test]
fn stdio_content_length_framing_works() {
    let mut child = Command::new(BIN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let req = json!({"jsonrpc":"2.0","id":9,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}).to_string();
    write!(stdin, "Content-Length: {}\r\n\r\n{}", req.len(), req).unwrap();
    stdin.flush().unwrap();
    drop(stdin);

    let mut header = String::new();
    stdout.read_line(&mut header).unwrap();
    assert!(header.starts_with("Content-Length:"), "{header}");
    let len: usize = header.split_once(':').unwrap().1.trim().parse().unwrap();
    let mut blank = String::new();
    stdout.read_line(&mut blank).unwrap();
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).unwrap();
    let val: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(val["id"], 9);
    assert_eq!(val["result"]["serverInfo"]["name"], "mcp-nixos");
    assert!(child.wait().unwrap().success());
}
