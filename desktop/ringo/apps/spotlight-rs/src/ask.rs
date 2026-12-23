//! Spotlight の「質問」(macOS 27 の Search or Ask 相当)。
//! Python 版 apps/spotlight/ask.py の Rust 移植。
//!
//! 答えは Claude Code (`claude -p`) / Codex (`codex exec`) /
//! Antigravity (`agy`) の CLI から得る。質問本文は必ず標準入力 (agy だけ
//! `-p=` に結合) で渡し、道具を一切持たせない引数で起動する。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

const MAX_TURNS: usize = 6;
const CONTEXT_ANSWER_LIMIT: usize = 1500;
const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
const KILL_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

// MCP サーバーを 1 つも持たない設定。--strict-mcp-config と組にして、
// 利用者が登録した MCP サーバーを読み込ませない。
const EMPTY_MCP_CONFIG: &str = "{\"mcpServers\":{}}";

const WEEKDAYS: [&str; 7] = ["月", "火", "水", "木", "金", "土", "日"];

pub const BACKEND_LABELS: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
];

pub fn normalize_backend(backend: &str) -> String {
    let value = backend.trim().to_lowercase();
    if ["claude", "codex", "antigravity"].contains(&value.as_str()) {
        value
    } else {
        "claude".into()
    }
}

pub fn backend_label(backend: &str) -> &'static str {
    match normalize_backend(backend).as_str() {
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        _ => "Claude Code",
    }
}

pub fn default_command(backend: &str) -> &'static str {
    match normalize_backend(backend).as_str() {
        "codex" => "codex",
        "antigravity" => "agy",
        _ => "claude",
    }
}

const JA_QUESTION_WORDS: [&str; 12] = [
    "なぜ", "なんで", "どうして", "どう", "何", "いつ", "どこ", "誰", "だれ", "どれ",
    "どちら", "どんな",
];

/// 入力が質問らしいか (検索モードの「✦ 質問する」行の位置を決める)。
pub fn looks_like_question(text: &str) -> bool {
    let text = text.trim();
    // `>` はコマンドの入口。質問と混ぜない。
    if text.chars().count() < 2 || text.starts_with('>') {
        return false;
    }
    let body = text.trim_end_matches(|c| ['?', '？', ' ', '　'].contains(&c));
    if body.is_empty() {
        return false;
    }
    if text.ends_with('?') || text.ends_with('？') {
        return true;
    }
    // 「〜ですか」「〜のか」。短い語 (すいか等) は名詞がほとんどなので 4 文字以上。
    if text.ends_with('か') && text.chars().count() >= 4 {
        return true;
    }
    if JA_QUESTION_WORDS.iter().any(|word| text.starts_with(word)) {
        return true;
    }
    // 英語は語の境界まで見る ("whatsapp" / "however" を質問にしない)。
    let lower = text.to_lowercase();
    let en = ["what", "how", "why", "who", "when", "where", "which"];
    en.iter().any(|word| {
        lower.starts_with(word)
            && lower[word.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_ascii_alphanumeric())
    })
}

fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut head: String = text.chars().take(limit).collect();
    let trimmed = head.trim_end().to_string();
    head = trimmed;
    head.push_str(" …(略)");
    head
}

/// CLI の標準入力へ渡す本文。続けての質問は前の問答を本文に載せ直す
/// (セッションを保存させずに毎回新しく起動するため)。
pub fn build_prompt(history: &[(String, String)], question: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let recent: &[(String, String)] =
        &history[history.len().saturating_sub(MAX_TURNS)..];
    if !recent.is_empty() {
        lines.push("これまでの会話 (古い順):".into());
        for (asked, answered) in recent {
            lines.push(format!("[質問] {}", asked.trim()));
            lines.push(format!("[回答] {}", clip(answered, CONTEXT_ANSWER_LIMIT)));
        }
        lines.push(String::new());
        lines.push("上の会話を踏まえて、次の質問に答えてください。".into());
    }
    lines.push(format!("[質問] {}", question.trim()));
    lines.join("\n")
}

/// 答え方の指示 (Claude は system、Codex は developer 指示)。
pub fn system_prompt() -> String {
    // 今日の日付は CLI 側が持たないのでここで補う (「今日は何曜日?」対策)。
    use chrono::Datelike;
    let now = chrono::Local::now();
    let weekday = WEEKDAYS[now.weekday().num_days_from_monday() as usize];
    format!(
        "あなたは Linux デスクトップの検索窓 (Spotlight) に組み込まれた、\
         Siri のようなアシスタントです。利用者の質問に日本語で簡潔に答えてください。\n\
         - 答えは 2〜4 文。手順や候補を並べるときだけ「- 」で始まる短い箇条書きを使う。\n\
         - 前置き・見出し・締めの挨拶は書かない。Markdown の強調記号 (** や #) は使わない。\n\
         - ファイルの読み書きやコマンドの実行はできない。必要なら手順を言葉で示す。\n\
         - 確かでないことは推測で埋めず、分からないと伝える。\n\
         今日は {} ({}) です。",
        now.format("%Y年%-m月%-d日"),
        weekday,
    )
}

fn codex_catalog_path() -> Option<PathBuf> {
    // Nix ビルド時に codex debug models --bundled から作る一覧。
    // 道具のメタデータだけを外したもので、無効化フラグより優先される
    // tool_mode などを揃える。
    let path = std::env::var("SPOTLIGHT_CODEX_CATALOG").unwrap_or_default();
    (!path.is_empty() && Path::new(&path).is_file()).then(|| PathBuf::from(path))
}

/// 選んだ CLI の引数。質問本文は標準入力 (agy だけは -p= に結合) で渡す。
pub fn build_argv(
    command: &str,
    model: &str,
    prompt_for_system: &str,
    backend: &str,
    body: &str,
) -> Vec<String> {
    let backend = normalize_backend(&backend);
    match backend.as_str() {
        "codex" => codex_argv(command, model, prompt_for_system),
        "antigravity" => antigravity_argv(command, model, prompt_for_system, body),
        _ => {
            let mut argv = vec![
                command.to_string(),
                "-p".into(),
                "--output-format".into(),
                "json".into(),
                "--no-session-persistence".into(),
                "--tools".into(),
                String::new(),
                "--strict-mcp-config".into(),
                "--mcp-config".into(),
                EMPTY_MCP_CONFIG.into(),
                "--permission-mode".into(),
                "dontAsk".into(),
                "--disable-slash-commands".into(),
                "--no-chrome".into(),
                "--system-prompt".into(),
                prompt_for_system.to_string(),
            ];
            if !model.is_empty() {
                argv.push("--model".into());
                argv.push(model.to_string());
            }
            argv
        }
    }
}

fn codex_argv(command: &str, model: &str, prompt_for_system: &str) -> Vec<String> {
    let mut argv = vec![
        command.to_string(),
        "exec".into(),
        "--json".into(),
        "--ephemeral".into(),
        "--ignore-user-config".into(),
        "--ignore-rules".into(),
        "--skip-git-repo-check".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--color".into(),
        "never".into(),
    ];
    let disabled_features = [
        "shell_tool", "unified_exec", "shell_snapshot", "code_mode", "code_mode_only",
        "view_image", "apps", "plugins", "remote_plugin", "hooks", "image_generation",
        "multi_agent", "multi_agent_v2", "goals", "skill_search", "sleep_tool",
        "tool_suggest", "workspace_dependencies", "browser_use", "computer_use",
        "context_management", "current_time_reminder", "deferred_executor",
        "request_permissions_tool", "standalone_web_search", "token_budget",
    ];
    let mut overrides: Vec<String> = vec![
        "approval_policy=\"never\"".into(),
        "web_search=\"disabled\"".into(),
        "project_doc_max_bytes=0".into(),
        "skills.include_instructions=false".into(),
        "skills.bundled.enabled=false".into(),
        "cloud.skills.enabled=false".into(),
        "tools.update_plan.enabled=false".into(),
        "tools.experimental_request_user_input.enabled=false".into(),
        "features.skip_host_skill_discovery=true".into(),
    ];
    if let Some(catalog) = codex_catalog_path() {
        overrides.push(format!(
            "model_catalog_json={}",
            serde_json::to_string(&catalog.to_string_lossy().to_string()).unwrap()
        ));
    }
    overrides.push(format!(
        "developer_instructions={}",
        serde_json::to_string(prompt_for_system).unwrap()
    ));
    overrides.extend(
        disabled_features
            .iter()
            .map(|feature| format!("features.{feature}=false")),
    );
    for value in overrides {
        argv.push("-c".into());
        argv.push(value);
    }
    if !model.is_empty() {
        argv.push("--model".into());
        argv.push(model.to_string());
    }
    // '-' は標準入力。質問そのものはプロセスの引数に残さない。
    argv.push("-".into());
    argv
}

fn antigravity_argv(command: &str, model: &str, prompt_for_system: &str, body: &str) -> Vec<String> {
    let mut argv = vec![
        command.to_string(),
        "--output-format".into(),
        "json".into(),
        "--disable-slash-commands".into(),
    ];
    if !model.is_empty() {
        argv.push(format!("--model={model}"));
    }
    // agy は -p を分離表記にすると後続引数を指示本文と食い違えるため結合。
    argv.push(format!("-p={prompt_for_system}\n\n{body}"));
    argv
}

/// 子プロセスへ渡す環境変数の差分。
fn child_environment(command: &mut Command, backend: &str) {
    command.env("NO_COLOR", "1").env("TERM", "dumb");
    match normalize_backend(backend).as_str() {
        "codex" => {
            command.env_remove("CODEX_THREAD_ID");
        }
        "antigravity" => {}
        _ => {
            // claude.ai 側のコネクターを読み込ませない。CLAUDECODE は
            // 入れ子扱いの印なので付けない (端末の Claude Code から
            // Spotlight を出しても独立した 1 回として動かす)。
            command.env("ENABLE_CLAUDEAI_MCP_SERVERS", "false");
            command.env_remove("CLAUDECODE");
        }
    }
}

fn resolve_command(command: &str, backend: &str) -> Option<String> {
    let command = if command.trim().is_empty() {
        default_command(backend).to_string()
    } else {
        command.trim().to_string()
    };
    if command.contains('/') {
        let path = shellexpand_home(&command);
        return (Path::new(&path).is_file()).then_some(path);
    }
    let path_var = std::env::var("PATH").unwrap_or_default();
    path_var
        .split(':')
        .map(|dir| format!("{dir}/{command}"))
        .find(|candidate| Path::new(candidate).is_file())
}

fn shellexpand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~") {
        format!("{}{rest}", std::env::var("HOME").unwrap_or_default())
    } else {
        path.to_string()
    }
}

/// CLI の作業ディレクトリ。ホームやリポジトリで起動すると CLI がそこの
/// 指示ファイルや git の状態を読むので、固定の空ディレクトリを使う。
fn neutral_workdir() -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = PathBuf::from(base).join("nix-spotlight").join("ask");
    if std::fs::create_dir_all(&path).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
        return path;
    }
    PathBuf::from("/tmp")
}

fn last_json_object(text: &str) -> Option<Value> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if value.is_object() {
            return Some(value);
        }
    }
    for line in text.lines().rev() {
        let line = line.trim();
        if line.starts_with('{') {
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                if value.is_object() {
                    return Some(value);
                }
            }
        }
    }
    None
}

fn tail(text: &str, limit: usize) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    format!("…{}", text.chars().skip(count - limit).collect::<String>())
}

/// CLI の出力を (回答, エラー) にする。どちらか一方だけが空でない。
pub fn parse_output(stdout: &str, stderr: &str, exit_status: i32, backend: &str) -> (String, String) {
    match normalize_backend(backend).as_str() {
        "codex" => return parse_codex_output(stdout, stderr, exit_status),
        "antigravity" => return parse_antigravity_output(stdout, stderr, exit_status),
        _ => {}
    }
    if let Some(payload) = last_json_object(stdout) {
        let result = payload
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let subtype = payload
            .get("subtype")
            .and_then(Value::as_str)
            .unwrap_or("success");
        if payload.get("is_error").and_then(Value::as_bool) == Some(true) || subtype != "success" {
            let detail = {
                let from_result = result.clone();
                if from_result.is_empty() {
                    payload
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or(subtype)
                        .to_string()
                } else {
                    from_result
                }
            };
            return (
                String::new(),
                if detail.is_empty() {
                    "claude がエラーを返しました".into()
                } else {
                    format!("claude がエラーを返しました: {detail}")
                },
            );
        }
        if result.is_empty() {
            return (String::new(), "claude から空の回答が返りました".into());
        }
        return (result, String::new());
    }
    if exit_status == 0 && !stdout.trim().is_empty() {
        return (stdout.trim().to_string(), String::new());
    }
    let detail = if stderr.trim().is_empty() {
        tail(stdout, 300)
    } else {
        tail(stderr, 300)
    };
    if detail.is_empty() {
        (String::new(), format!("claude が応答しませんでした (終了コード {exit_status})"))
    } else {
        (
            String::new(),
            format!("claude が失敗しました (終了コード {exit_status}): {detail}"),
        )
    }
}

fn parse_antigravity_output(stdout: &str, stderr: &str, exit_status: i32) -> (String, String) {
    let Some(payload) = last_json_object(stdout) else {
        let detail = if stderr.trim().is_empty() {
            tail(stdout, 300)
        } else {
            tail(stderr, 300)
        };
        let message = format!("Antigravity が失敗しました (終了コード {exit_status})");
        return (
            String::new(),
            if detail.is_empty() { message } else { format!("{message}: {detail}") },
        );
    };
    let response = payload
        .get("response")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let status = payload.get("status").and_then(Value::as_str).unwrap_or_default();
    if !status.is_empty() && status != "SUCCESS" {
        let detail = if response.is_empty() {
            payload
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or(status)
                .to_string()
        } else {
            response
        };
        return (
            String::new(),
            format!("Antigravity がエラーを返しました: {detail}"),
        );
    }
    if response.is_empty() {
        return (String::new(), "Antigravity から空の回答が返りました".into());
    }
    (response, String::new())
}

fn codex_error_detail(value: &Value) -> String {
    if let Some(object) = value.as_object() {
        for key in ["message", "error"] {
            let detail = codex_error_detail(object.get(key).unwrap_or(&Value::Null));
            if !detail.is_empty() {
                return detail;
            }
        }
        return String::new();
    }
    value.as_str().unwrap_or_default().trim().to_string()
}

fn parse_codex_output(stdout: &str, stderr: &str, exit_status: i32) -> (String, String) {
    let mut answer = String::new();
    let mut failure = String::new();
    let mut completed = false;
    let mut failed = false;
    for line in stdout.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue; // CLI の警告が混ざっても、本文にしない。
        };
        let Some(event) = event.as_object() else { continue };
        match event.get("type").and_then(Value::as_str) {
            Some("item.completed") => {
                let item = event.get("item").and_then(Value::as_object);
                if item.and_then(|item| item.get("type")).and_then(Value::as_str)
                    == Some("agent_message")
                {
                    if let Some(text) = item.and_then(|item| item.get("text")).and_then(Value::as_str)
                    {
                        answer = text.trim().to_string();
                    }
                }
            }
            Some("turn.completed") => completed = true,
            Some("turn.failed") | Some("error") => {
                failed = true;
                let detail = codex_error_detail(
                    event
                        .get("error")
                        .or(event.get("message"))
                        .unwrap_or(&Value::Null),
                );
                if !detail.is_empty() {
                    failure = detail;
                }
            }
            _ => {}
        }
    }
    if failed || exit_status != 0 {
        let detail = if failure.is_empty() {
            tail(stderr, 300)
        } else {
            tail(&failure, 300)
        };
        let message = format!("Codex が失敗しました (終了コード {exit_status})");
        return (
            String::new(),
            if detail.is_empty() { message } else { format!("{message}: {detail}") },
        );
    }
    if !completed {
        let detail = tail(stderr, 300);
        let message = "Codex の回答を最後まで受け取れませんでした";
        return (
            String::new(),
            if detail.is_empty() { message.into() } else { format!("{message}: {detail}") },
        );
    }
    if answer.is_empty() {
        return (String::new(), "Codex から空の回答が返りました".into());
    }
    (answer, String::new())
}

/// 表示用に Markdown の名残を落とす (ラベルは生の文字列で出すため)。
pub fn tidy_answer(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in text.trim().lines() {
        let stripped = line.trim_start();
        let indent = &line[..line.len() - stripped.len()];
        let mut stripped = stripped.to_string();
        if let Some(rest) = stripped.strip_prefix('#') {
            let rest = rest.trim_start_matches('#');
            stripped = rest.trim_start().to_string();
        }
        for bullet in ["- ", "* ", "・ "] {
            if let Some(rest) = stripped.strip_prefix(bullet) {
                stripped = format!("• {rest}");
                break;
            }
        }
        lines.push(format!("{indent}{stripped}"));
    }
    let mut text = lines.join("\n");
    while let (Some(start), Some(end)) = (text.find("**"), text.find("**").map(|i| i + 2)) {
        if let Some(finish) = text[end..].find("**") {
            let inner = text[end..end + finish].to_string();
            text = format!("{}{inner}{}", &text[..start], &text[end + finish + 2..]);
        } else {
            break;
        }
    }
    text = text.replace('`', "");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    text
}

pub fn config_path() -> PathBuf {
    PathBuf::from(glib_user_config_dir())
        .join("nix-spotlight")
        .join("config.json")
}

/// ~/.config/nix-spotlight/config.json から (backend, command, model)。
/// Python 版の active_ask_command / active_ask_model と同じく、
/// backend ごとの設定を読む。
pub fn config_ask() -> (String, String, String) {
    let config = config_path();
    let values: Value = std::fs::read(&config)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let backend = normalize_backend(
        values.get("ask_backend").and_then(Value::as_str).unwrap_or("claude"),
    );
    let (cmd_key, model_key) = match backend.as_str() {
        "codex" => ("ask_codex_command", "ask_codex_model"),
        "antigravity" => ("ask_antigravity_command", "ask_antigravity_model"),
        _ => ("ask_command", "ask_model"),
    };
    let command = values
        .get(cmd_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_command(&backend).to_string());
    let model = values
        .get(model_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    (backend, command, model)
}

/// ask_backend だけを ~/.config/nix-spotlight/config.json に原子的に保存する。
pub fn save_ask_backend(backend: &str) -> Result<(), String> {
    if !BACKEND_LABELS.iter().any(|(id, _)| *id == backend) {
        return Err("不明な AI エージェントです".into());
    }
    let path = config_path();
    let mut values: serde_json::Map<String, Value> = match std::fs::read_to_string(&path) {
        Ok(content) => match serde_json::from_str::<Value>(&content) {
            Ok(Value::Object(map)) => map,
            Ok(_) => return Err("設定ファイルは JSON オブジェクトで指定してください".into()),
            Err(err) => return Err(format!("設定ファイルを読めません: {err}")),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(err) => return Err(format!("設定ファイルを読めません: {err}")),
    };
    values.insert("ask_backend".into(), Value::String(backend.to_string()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("ディレクトリを作成できません: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut rendered =
        serde_json::to_string_pretty(&Value::Object(values)).map_err(|e| e.to_string())?;
    rendered.push('\n');
    std::fs::write(&tmp, rendered).map_err(|e| format!("書き込みできません: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存できません: {e}")
    })
}

fn glib_user_config_dir() -> String {
    let base = std::env::var("XDG_CONFIG_HOME").unwrap_or_default();
    if std::path::Path::new(&base).is_absolute() {
        base
    } else {
        format!("{}/.config", std::env::var("HOME").unwrap_or_default())
    }
}

/// 質問を CLI へ送って (回答, エラー) を返す (キャンセル・タイムアウト対応)。
pub fn ask_with_cancel(
    command: &str,
    model: &str,
    backend: &str,
    history: &[(String, String)],
    question: &str,
    timeout: std::time::Duration,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> (String, String) {
    use std::sync::atomic::Ordering;
    let backend = normalize_backend(backend);
    let Some(program) = resolve_command(command, &backend) else {
        return (
            String::new(),
            format!("{} が見つかりません", default_command(&backend)),
        );
    };
    let prompt = system_prompt();
    let body = build_prompt(history, question);
    let argv = build_argv(&program, model, &prompt, &backend, &body);

    let mut process = {
        let mut builder = Command::new(&argv[0]);
        builder
            .args(&argv[1..])
            .current_dir(neutral_workdir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        child_environment(&mut builder, &backend);
        match builder.spawn() {
            Ok(process) => process,
            Err(error) => return (String::new(), format!("CLI を起動できません: {error}")),
        }
    };
    {
        let mut stdin = process.stdin.take();
        if let Some(stdin) = stdin.as_mut() {
            let _ = stdin.write_all(body.as_bytes());
        }
    }
    let started = std::time::Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = process.kill();
            let _ = process.wait();
            return (String::new(), String::new());
        }
        match process.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() > timeout {
                    let _ = process.kill();
                    let _ = process.wait();
                    return (String::new(), "質問への応答を待つ時間を超えました".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(error) => return (String::new(), format!("CLI の実行に失敗しました: {error}")),
        }
    }
    let _ = KILL_GRACE;
    let output = match process.wait_with_output() {
        Ok(output) => output,
        Err(error) => return (String::new(), format!("CLI の出力を受け取れません: {error}")),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let code = output.status.code().unwrap_or(-1);
    parse_output(&stdout, &stderr, code, &backend)
}

#[allow(dead_code)]
pub fn ask(
    command: &str,
    model: &str,
    backend: &str,
    history: &[(String, String)],
    question: &str,
) -> (String, String) {
    ask_with_cancel(
        command,
        model,
        backend,
        history,
        question,
        DEFAULT_TIMEOUT,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_detection() {
        assert!(looks_like_question("今日は何曜日?"));
        assert!(looks_like_question("なぜ空は青い"));
        assert!(!looks_like_question("firefox")); // 接頭辞が英語質問語ではない        assert!(!looks_like_question("what"));
        assert!(looks_like_question("what is nix"));
        assert!(!looks_like_question("whatsapp"));
        assert!(!looks_like_question(">"));
        assert!(!looks_like_question("> rm -rf"));
        assert!(!looks_like_question(""));
        assert!(!looks_like_question("すいか")); // 「〜か」でも 3 文字
        // Python 版と同じく「〜とは」は質問にしない (迷ったら質問にしない側)。
        assert!(!looks_like_question("ニックスとは"));
    }

    #[test]
    fn prompt_puts_question_last() {
        let prompt = build_prompt(&[], "firefox とは");
        assert!(prompt.ends_with("[質問] firefox とは"));
        let prompt = build_prompt(
            &[("前".to_string(), "前々".to_string())],
            "/slash で始まる質問",
        );
        // 先頭が '/' の入力がスラッシュコマンドに解釈されないよう、質問行は
        // 必ず [質問] プレフィックスを付ける (履歴がある場合は先頭にヘッダー)。
        assert!(prompt.starts_with("これまでの会話"));
        assert!(prompt.contains("[質問] 前"));
        assert!(prompt.contains("上の会話を踏まえて"));
    }

    #[test]
    fn claude_argv_keeps_tools_empty() {
        let argv = build_argv("claude", "sonnet", "SYS", "claude", "body");
        let tools_at = argv.iter().position(|a| a == "--tools").unwrap();
        // --tools の直後は空文字、その次は別のオプション。
        assert_eq!(argv[tools_at + 1], "");
        assert!(argv[tools_at + 2].starts_with("--"));
        let joined = argv.join(" ");
        assert!(joined.contains("--model sonnet"));
        assert!(!joined.contains("body")); // 本文は標準入力へ渡す
    }

    #[test]
    fn antigravity_binds_body_to_p() {
        let argv = build_argv("agy", "", "SYS", "antigravity", "QUESTION");
        let bound = argv.iter().find(|a| a.starts_with("-p=")).unwrap();
        assert!(bound.contains("SYS") && bound.contains("QUESTION"));
    }

    #[test]
    fn output_parsing_per_backend() {
        let (answer, error) = parse_output(
            "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"はい\"}",
            "",
            0,
            "claude",
        );
        assert_eq!((answer.as_str(), error.as_str()), ("はい", ""));

        let (_, error) = parse_output("", "boom", 1, "claude");
        assert!(error.contains("終了コード 1"));

        let (answer, error) = parse_codex_output(
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"答え\"}}\n\
             {\"type\":\"turn.completed\"}",
            "",
            0,
        );
        assert_eq!((answer.as_str(), error.as_str()), ("答え", ""));

        let (_, error) = parse_codex_output(
            "{\"type\":\"turn.failed\",\"error\":{\"message\":\"nope\"}}",
            "",
            1,
        );
        assert!(error.contains("nope"));

        let (answer, _) = parse_antigravity_output(
            "{\"status\":\"SUCCESS\",\"response\":\"OK\"}",
            "",
            0,
        );
        assert_eq!(answer, "OK");
    }

    #[test]
    fn tidy_answer_strips_markdown() {
        let tidy = tidy_answer("# 見出し\n**強調** と `code`\n- 項目");
        assert!(tidy.starts_with("見出し"));
        assert!(!tidy.contains("**") && !tidy.contains('`'));
        assert!(tidy.contains("• 項目"));
    }

    #[test]
    fn backend_normalization_falls_back_to_claude() {
        assert_eq!(normalize_backend("CODEX"), "codex");
        assert_eq!(normalize_backend("unknown"), "claude");
    }
}
