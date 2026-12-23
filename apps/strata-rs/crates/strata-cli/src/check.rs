//! Live Strata diagnostic checker (`strata-check`), replacing `check-strata.py`.

use crate::http_local::{request_http, split_http_url};
use crate::paths::expand_tilde;
use serde_json::Value;
use std::fs;
use std::time::{Duration, Instant};

const OK: &str = "OK  ";
const NG: &str = "NG  ";

pub struct CheckArgs {
    pub base_url: String,
    pub key_file: String,
    pub chat: bool,
    pub prefix_test: bool,
}

fn call_json(
    host: &str,
    port: u16,
    base_path: &str,
    method: &str,
    endpoint: &str,
    key: Option<&str>,
    body: Option<&Value>,
    timeout: Duration,
) -> (u16, Value) {
    let path = format!("{base_path}{endpoint}");
    let body_bytes = body.map(|v| serde_json::to_vec(v).unwrap_or_default());
    match request_http(
        host,
        port,
        method,
        &path,
        key,
        body_bytes.as_deref(),
        timeout,
        2_097_152,
    ) {
        Ok(resp) => {
            let val = resp
                .json()
                .unwrap_or_else(|_| serde_json::json!({ "raw": "" }));
            (resp.status, val)
        }
        Err(e) => (0, serde_json::json!({ "error": e })),
    }
}

fn chat_once(
    host: &str,
    port: u16,
    base_path: &str,
    key: &str,
    model: &str,
    messages: Value,
    max_tokens: u64,
) -> (u16, Value, f64) {
    let payload = serde_json::json!({
        "model": model,
        "messages": messages,
        "max_completion_tokens": max_tokens,
        "temperature": 0,
        "reasoning_effort": "none",
        "stream": false
    });
    let t0 = Instant::now();
    let (st, val) = call_json(
        host,
        port,
        base_path,
        "POST",
        "/v1/chat/completions",
        Some(key),
        Some(&payload),
        Duration::from_secs(300),
    );
    (st, val, t0.elapsed().as_secs_f64())
}

pub fn run_check(args: &CheckArgs) -> i32 {
    let raw = args.base_url.trim().trim_end_matches('/');
    let root = raw.strip_suffix("/v1").unwrap_or(raw);
    let (host, port, base_path) = match split_http_url(root) {
        Ok(parts) => parts,
        Err(e) => {
            println!("{NG}{e}");
            return 1;
        }
    };

    let (st, h) = call_json(&host, port, &base_path, "GET", "/health", None, None, Duration::from_secs(300));
    if st != 200 || h.get("service").and_then(Value::as_str) != Some("strata") {
        println!("{NG}/health: HTTP {st} {h}");
        return 1;
    }
    println!(
        "{OK}/health: model={} max_context={} loaded={} images={} api_key={}",
        val_disp(h.get("model")),
        val_disp(h.get("max_context")),
        val_disp(h.get("loaded")),
        val_disp(h.get("images")),
        val_disp(h.get("api_key")),
    );

    let key_path = expand_tilde(&args.key_file);
    let key = match fs::read_to_string(&key_path) {
        Ok(s) => s.trim().to_string(),
        Err(_) => {
            println!(
                "{NG}キーファイルを読めません: {}（make-key-file.sh で作る）",
                key_path.display()
            );
            return 1;
        }
    };

    let (st, s) = call_json(
        &host,
        port,
        &base_path,
        "GET",
        "/strata/models",
        Some(&key),
        None,
        Duration::from_secs(300),
    );
    if st != 200 {
        let err = s.get("error").unwrap_or(&s);
        println!("{NG}/strata/models: HTTP {st} {err}");
        return 1;
    }

    let current = s.get("current").and_then(Value::as_str).unwrap_or("");
    println!(
        "{OK}/strata/models: 現在={current} 状態={} 読み込み済み={} busy={}",
        val_disp(s.get("state")),
        val_disp(s.get("loaded")),
        val_disp(s.get("busy")),
    );

    if let Some(models) = s.get("models").and_then(Value::as_array) {
        for m in models {
            if m.get("installed").and_then(Value::as_bool) == Some(true) {
                let id = m.get("id").and_then(Value::as_str).unwrap_or("");
                let mname = m.get("model_name").and_then(Value::as_str).unwrap_or("");
                let mark = if id == current { "▶" } else { " " };
                let vis = val_disp(m.get("visible"));
                println!("      {mark} {id:<18} {mname:<42} 表示={vis}");
            }
        }
    }

    if !args.chat && !args.prefix_test {
        return 0;
    }

    if s.get("busy").and_then(Value::as_bool) == Some(true) {
        println!("{NG}Strata が処理中です。終わってから実行してください（他の作業を邪魔しないため）");
        return 1;
    }
    let Some(model) = h.get("model").and_then(Value::as_str) else {
        println!("{NG}/health returned no model string");
        return 1;
    };

    let mut bad = false;
    if args.chat {
        let msgs = serde_json::json!([{ "role": "user", "content": "OK とだけ答えて。" }]);
        let (st, j, dt) = chat_once(&host, port, &base_path, &key, model, msgs, 16);
        if st != 200 {
            let err = j.get("error").unwrap_or(&j);
            println!("{NG}推論: HTTP {st} {err}");
            return 1;
        }
        let u = j.get("usage");
        let t = j.get("timings");
        println!(
            "{OK}推論: {dt:.1}s prompt={} completion={} cache_n={} prompt_per_second={}",
            val_disp(u.and_then(|x| x.get("prompt_tokens"))),
            val_disp(u.and_then(|x| x.get("completion_tokens"))),
            val_disp(t.and_then(|x| x.get("cache_n"))),
            val_disp(t.and_then(|x| x.get("prompt_per_second"))),
        );
    }

    if args.prefix_test {
        let prefix = "これはプレフィックスキャッシュの試験用の文章です。".repeat(120);
        let mut outs = Vec::new();
        for tail in ["最後に「あ」と答えて。", "最後に「い」と答えて。"] {
            let content = format!("{prefix}{tail}");
            let msgs = serde_json::json!([{ "role": "user", "content": content }]);
            let (st, j, dt) = chat_once(&host, port, &base_path, &key, model, msgs, 8);
            if st != 200 {
                let err = j.get("error").unwrap_or(&j);
                println!("{NG}推論: HTTP {st} {err}");
                return 1;
            }
            let p = j
                .get("usage")
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let c = j
                .get("usage")
                .and_then(|u| u.get("prompt_tokens_details"))
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            outs.push((dt, p, c));
        }
        let (d1, p1, c1) = outs[0];
        let (d2, p2, c2) = outs[1];
        let ok = p2 > 0 && (c2 as f64 / p2 as f64) >= 0.5;
        if !ok {
            bad = true;
        }
        println!(
            "{}プレフィックスキャッシュ: 1 回目 {d1:.1}s cached={c1}/{p1} → 2 回目 {d2:.1}s cached={c2}/{p2}（2 回目の命中が 50% 以上なら合格）",
            if ok { OK } else { NG }
        );
    }

    if bad { 1 } else { 0 }
}

fn val_disp(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_string(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use tempfile::TempDir;

    #[test]
    fn check_reads_health_and_models_without_echoing_key() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if i == 1 {
                    assert!(req.contains("Authorization: Bearer check-secret"));
                }
                let body = if i == 0 {
                    r#"{"service":"strata","model":"qwen4-35b-a3b-gsq-rco-q4_k_s","max_context":524288,"loaded":false,"images":true,"api_key":true}"#
                } else {
                    r#"{"current":"qwen4_q4_k_s","state":"ready","loaded":false,"busy":false,"models":[{"id":"qwen4_q4_k_s","installed":true,"visible":true,"model_name":"qwen4-35b-a3b-gsq-rco-q4_k_s"}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let dir = TempDir::new().unwrap();
        let key_path = dir.path().join("opencode.key");
        fs::write(&key_path, "check-secret\n").unwrap();

        let code = run_check(&CheckArgs {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            key_file: key_path.to_string_lossy().into_owned(),
            chat: false,
            prefix_test: false,
        });
        handle.join().unwrap();
        assert_eq!(code, 0);
    }
}
