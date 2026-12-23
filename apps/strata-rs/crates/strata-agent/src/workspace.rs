//! 7-tool workspace implementation and JSON Schema validation matching `agent-mcp.py`.

use crate::launcher::passwd_user;
use crate::supervise::{MAX_OUTPUT_BYTES, run_process};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::FromRawFd;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const MAX_FILE_BYTES: usize = 1024 * 1024;
pub const WORKSPACE_META_FIELD: &str = "strata/workspace";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArgKind {
    String,
    Boolean,
    Integer,
    Number,
}

struct PropSpec {
    kind: ArgKind,
    minimum: Option<f64>,
    exclusive_minimum: Option<f64>,
    maximum: Option<f64>,
}

/// Return the exact MCP `TOOLS` array for `tools/list`.
pub fn tools_list() -> Value {
    json!([
        {
            "name": "workspace_info",
            "description": "Read first: default working directory, host user permissions, tools and action rules. Reply in Japanese unless asked otherwise.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            }
        },
        {
            "name": "list_files",
            "description": "List host files accessible to the current user. Absolute paths, parent paths and symlinks are supported; relative paths start at the default workspace. Recursion skips .git. Results are bounded.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "recursive": { "type": "boolean" },
                    "max_entries": { "type": "integer", "minimum": 1, "maximum": 1000 }
                },
                "required": [],
                "additionalProperties": false
            }
        },
        {
            "name": "read_file",
            "description": "Read an accessible UTF-8 host file with line numbers. Accepts absolute paths and paths relative to the default workspace. Read existing content before editing. Maximum file size 1 MiB.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "max_lines": { "type": "integer", "minimum": 1, "maximum": 1000 }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "write_file",
            "description": "Create a UTF-8 host file wherever the current user has permission. Accepts absolute paths and paths relative to the default workspace. Existing files are refused unless overwrite is explicitly true; read before replacing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "overwrite": { "type": "boolean" }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "edit_file",
            "description": "Replace exact old_text in an accessible host file after reading it. Accepts absolute paths and paths relative to the default workspace. Requires exactly one match unless replace_all=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["path", "old_text", "new_text"],
                "additionalProperties": false
            }
        },
        {
            "name": "search_text",
            "description": "Search accessible host text with ripgrep using an absolute path or a path relative to the default workspace; fixed text by default, hidden files excluded. Returns bounded matching lines.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "path": { "type": "string" },
                    "glob": { "type": "string" },
                    "regex": { "type": "boolean" },
                    "case_sensitive": { "type": "boolean" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "run_command",
            "description": "Run bash on the host as the current user with inherited environment and host network access. Accepts any accessible cwd; defaults to the workspace. Normal OS permissions apply and ordinary user commands run unchanged. For admin work the task requires, run plain sudo (or sudo -A) on the single command that needs it; a masked password dialog appears only when sudo needs a password, so set timeout_seconds>=180 for that call, never ask a password in chat, never invoke the askpass helper directly, and never authenticate with sudo -n or sudo -S. If a block fails on the privileged step, rerun only that sudo command, never the whole block. Report actual output, never claim unrun actions. Background processes are stopped.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "timeout_seconds": { "type": "number", "exclusiveMinimum": 0, "maximum": 3600 }
                },
                "required": ["command"],
                "additionalProperties": false
            }
        }
    ])
}

fn tool_spec(name: &str) -> Option<(Vec<&'static str>, HashMap<&'static str, PropSpec>)> {
    let mut props = HashMap::new();
    let req = match name {
        "workspace_info" => vec![],
        "list_files" => {
            props.insert("path", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("recursive", PropSpec { kind: ArgKind::Boolean, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("max_entries", PropSpec { kind: ArgKind::Integer, minimum: Some(1.0), exclusive_minimum: None, maximum: Some(1000.0) });
            vec![]
        }
        "read_file" => {
            props.insert("path", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("start_line", PropSpec { kind: ArgKind::Integer, minimum: Some(1.0), exclusive_minimum: None, maximum: None });
            props.insert("max_lines", PropSpec { kind: ArgKind::Integer, minimum: Some(1.0), exclusive_minimum: None, maximum: Some(1000.0) });
            vec!["path"]
        }
        "write_file" => {
            props.insert("path", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("content", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("overwrite", PropSpec { kind: ArgKind::Boolean, minimum: None, exclusive_minimum: None, maximum: None });
            vec!["path", "content"]
        }
        "edit_file" => {
            props.insert("path", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("old_text", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("new_text", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("replace_all", PropSpec { kind: ArgKind::Boolean, minimum: None, exclusive_minimum: None, maximum: None });
            vec!["path", "old_text", "new_text"]
        }
        "search_text" => {
            props.insert("query", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("path", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("glob", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("regex", PropSpec { kind: ArgKind::Boolean, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("case_sensitive", PropSpec { kind: ArgKind::Boolean, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("max_results", PropSpec { kind: ArgKind::Integer, minimum: Some(1.0), exclusive_minimum: None, maximum: Some(500.0) });
            vec!["query"]
        }
        "run_command" => {
            props.insert("command", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("cwd", PropSpec { kind: ArgKind::String, minimum: None, exclusive_minimum: None, maximum: None });
            props.insert("timeout_seconds", PropSpec { kind: ArgKind::Number, minimum: None, exclusive_minimum: Some(0.0), maximum: Some(3600.0) });
            vec!["command"]
        }
        _ => return None,
    };
    Some((req, props))
}

pub fn validate_arguments(name: &str, args: &Value) -> Result<(), String> {
    let (required, props) = tool_spec(name).ok_or_else(|| format!("Unknown tool: {name}"))?;
    let obj = args
        .as_object()
        .ok_or_else(|| "arguments must be an object".to_string())?;

    let known: HashSet<&str> = props.keys().copied().collect();
    let mut unknown: Vec<&str> = obj
        .keys()
        .map(String::as_str)
        .filter(|k| !known.contains(k))
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        return Err(format!("Unknown arguments: {}", unknown.join(", ")));
    }
    for req_key in required {
        if !obj.contains_key(req_key) {
            return Err(format!("Missing argument: {req_key}"));
        }
    }

    for (key, value) in obj {
        let spec = &props[key.as_str()];
        let num_opt: Option<f64> = match spec.kind {
            ArgKind::String => {
                if !value.is_string() {
                    return Err(format!("{key} must be string"));
                }
                None
            }
            ArgKind::Boolean => {
                if !value.is_boolean() {
                    return Err(format!("{key} must be boolean"));
                }
                None
            }
            ArgKind::Integer => {
                let Some(n) = value.as_i64() else {
                    return Err(format!("{key} must be integer"));
                };
                Some(n as f64)
            }
            ArgKind::Number => {
                let Some(n) = value.as_f64() else {
                    return Err(format!("{key} must be number"));
                };
                Some(n)
            }
        };

        if let Some(n) = num_opt {
            if let Some(min) = spec.minimum
                && n < min
            {
                return Err(format!("{key} is below its minimum"));
            }
            if let Some(emin) = spec.exclusive_minimum
                && !(n > emin)
            {
                return Err(format!("{key} must be positive"));
            }
            if let Some(max) = spec.maximum
                && !(n <= max)
            {
                return Err(format!("{key} exceeds its maximum"));
            }
        }
    }
    Ok(())
}

pub struct Workspace {
    pub root: PathBuf,
    pub bash: Option<String>,
    pub rg: Option<String>,
}

impl Workspace {
    pub fn new(root: &Path) -> Result<Self, String> {
        if !root.is_absolute() || !root.is_dir() {
            return Err("STRATA_AGENT_WORKSPACE must name an existing absolute directory".to_string());
        }
        let resolved = fs::canonicalize(root)
            .map_err(|_| "STRATA_AGENT_WORKSPACE must name an existing absolute directory".to_string())?;
        let cpath = CString::new(resolved.as_os_str().as_bytes())
            .map_err(|_| "workspace path contains NUL".to_string())?;
        let accessible = unsafe { libc::access(cpath.as_ptr(), libc::R_OK | libc::X_OK) == 0 };
        if !accessible {
            return Err("workspace must be a readable and searchable directory".to_string());
        }
        let bash = env::var("STRATA_AGENT_BASH")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| which_bin("bash"));
        let rg = env::var("STRATA_AGENT_RG")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| which_bin("rg"));
        Ok(Self {
            root: resolved,
            bash,
            rg,
        })
    }

    pub fn resolve_path(
        &self,
        value: &str,
        kind: Option<PathKind>,
        exists: bool,
    ) -> Result<PathBuf, String> {
        if value.is_empty() || value.contains('\0') {
            return Err("path must be a nonempty string".to_string());
        }
        let expanded = expand_tilde(value);
        let raw_target = if expanded.is_absolute() {
            expanded
        } else {
            self.root.join(expanded)
        };
        let target = resolve_non_strict(&raw_target);

        let meta = fs::metadata(&target);
        if exists && meta.is_err() {
            return Err("path does not exist".to_string());
        }
        if let Ok(m) = meta {
            let ft = m.file_type();
            match kind {
                Some(PathKind::File) if !ft.is_file() => {
                    return Err("path must be a regular file".to_string());
                }
                Some(PathKind::Directory) if !ft.is_dir() => {
                    return Err("path must be a directory".to_string());
                }
                None if !(ft.is_file() || ft.is_dir()) => {
                    return Err("special files are not allowed".to_string());
                }
                _ => {}
            }
        } else if let Ok(lm) = fs::symlink_metadata(&target) {
            // Catch broken symlinks or non-stat'able special entries cleanly.
            let ft = lm.file_type();
            if ft.is_fifo() || ft.is_socket() || ft.is_char_device() || ft.is_block_device() {
                return Err("special files are not allowed".to_string());
            }
        }
        Ok(target)
    }

    pub fn relative_display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.root) {
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => path.to_string_lossy().into_owned(),
        }
    }

    pub fn read_file_bytes(&self, path: &Path) -> Result<String, String> {
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| "path contains NUL".to_string())?;
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!(
                "cannot open {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let meta = file
            .metadata()
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        if !meta.file_type().is_file() {
            return Err("path must be a regular file".to_string());
        }
        let mut buf = Vec::new();
        (&mut file)
            .take((MAX_FILE_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed reading {}: {e}", path.display()))?;
        if buf.len() > MAX_FILE_BYTES {
            return Err("file exceeds the 1 MiB read limit".to_string());
        }
        String::from_utf8(buf).map_err(|e| format!("invalid UTF-8: {e}"))
    }

    pub fn write_file_bytes(
        &self,
        path: &Path,
        content: &str,
        overwrite: bool,
    ) -> Result<Value, String> {
        let data = content.as_bytes();
        if data.len() > MAX_FILE_BYTES {
            return Err("content exceeds the 1 MiB write limit".to_string());
        }
        let parent = path
            .parent()
            .ok_or_else(|| "path must have a parent directory".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating parent directory: {e}"))?;

        if !overwrite {
            let cpath = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| "path contains NUL".to_string())?;
            let fd = unsafe {
                libc::open(
                    cpath.as_ptr(),
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    0o644,
                )
            };
            if fd < 0 {
                return Err(format!(
                    "file already exists or cannot be created ({}): {}",
                    path.display(),
                    std::io::Error::last_os_error()
                ));
            }
            let mut file = unsafe { File::from_raw_fd(fd) };
            file.write_all(data)
                .map_err(|e| format!("failed writing {}: {e}", path.display()))?;
        } else {
            let old_mode = fs::metadata(path)
                .map(|m| m.mode() & 0o777)
                .unwrap_or(0o644);
            let pid = std::process::id();
            let mut attempt = 0u32;
            let (tmp_path, mut tmp_file) = loop {
                let candidate = parent.join(format!(".strata-edit-{pid}-{attempt}"));
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(old_mode)
                    .open(&candidate)
                {
                    Ok(f) => break (candidate, f),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 128 => {
                        attempt += 1;
                    }
                    Err(e) => return Err(format!("failed creating temp file: {e}")),
                }
            };

            let write_res = (|| -> std::io::Result<()> {
                tmp_file.write_all(data)?;
                unsafe {
                    use std::os::unix::io::AsRawFd;
                    libc::fchmod(tmp_file.as_raw_fd(), old_mode as libc::mode_t);
                }
                tmp_file.flush()?;
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("failed writing temp file: {e}"));
            }
            drop(tmp_file);
            if let Err(e) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("failed replacing {}: {e}", path.display()));
            }
        }

        Ok(json!({
            "path": self.relative_display(path),
            "bytes_written": data.len(),
        }))
    }

    pub fn call(&self, name: &str, args: &Value, cancel: &AtomicBool) -> Result<Value, String> {
        validate_arguments(name, args)?;
        if cancel.load(Ordering::SeqCst) {
            return Err("operation cancelled".to_string());
        }
        let obj = args.as_object().unwrap();
        let mut is_error = false;
        let result = match name {
            "workspace_info" => {
                let (pw_name, _) = passwd_user();
                let uid = unsafe { libc::getuid() };
                let euid = unsafe { libc::geteuid() };
                json!({
                    "workspace": self.root.to_string_lossy(),
                    "workspace_is_access_boundary": false,
                    "execution_environment": "host",
                    "sandboxed": false,
                    "network": "host",
                    "environment": "inherited",
                    "user": pw_name,
                    "uid": uid,
                    "euid": euid,
                    "file_limit_bytes": MAX_FILE_BYTES,
                    "command_output_limit_bytes": MAX_OUTPUT_BYTES,
                    "command_timeout_max_seconds": 3600,
                    "rules": [
                        "原則として日本語で回答し、依頼された作業をツールで実行する。",
                        "ファイルの内容と実行結果を確認し、未実行の操作を完了と報告しない。",
                        "既存ファイルは読んでから編集する。相対パスはこの作業フォルダーが基準。",
                        "作業フォルダーは既定の場所でありアクセス範囲の制限ではない。絶対パス・親ディレクトリ・シンボリックリンクも利用できる。",
                        "シェルはホストの実行ユーザー権限で動く。ホストの環境変数・ネットワークを継承し、通常の OS 権限に従ってファイルへアクセスする。",
                        "自動的な root 権限の付与はない。/nix/store などの NixOS 自体の保護は残り、管理操作には通常の認証と権限が必要。",
                        "通常のユーザーコマンドはそのまま実行する。依頼に不可欠な管理操作は sudo（または sudo -A）で必要な 1 コマンドだけを実行し、パスワードが必要になるとマスクされたGUIが表示される。認証を伴う実行は timeout_seconds を 180 以上にする。チャットでパスワードを尋ねない。askpass を直接起動しない。sudo -n や sudo -S で認証を試みない。失敗したシェルブロックを丸ごと再実行しない。"
                    ],
                    "tools": [
                        "workspace_info", "list_files", "read_file",
                        "write_file", "edit_file", "search_text", "run_command"
                    ]
                })
            }
            "list_files" => {
                let path_val = obj.get("path").and_then(Value::as_str).unwrap_or(".");
                let base = self.resolve_path(path_val, Some(PathKind::Directory), true)?;
                let limit = obj
                    .get("max_entries")
                    .and_then(Value::as_u64)
                    .unwrap_or(200) as usize;
                let recursive = obj
                    .get("recursive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let mut entries = Vec::new();
                let mut pending = vec![base];
                let mut truncated = false;
                while let Some(dir) = pending.pop() {
                    let scan = fs::read_dir(&dir)
                        .map_err(|e| format!("failed reading {}: {e}", dir.display()))?;
                    let mut children = Vec::new();
                    for item in scan {
                        let Ok(entry) = item else { continue };
                        if children.len() > limit {
                            truncated = true;
                            break;
                        }
                        children.push(entry);
                    }
                    children.sort_by_key(|e| e.file_name());
                    for entry in children {
                        if entries.len() >= limit {
                            truncated = true;
                            break;
                        }
                        let path = entry.path();
                        let ft = entry.file_type().ok();
                        let kind = match ft {
                            Some(t) if t.is_symlink() => "symlink",
                            Some(t) if t.is_dir() => "directory",
                            Some(t) if t.is_file() => "file",
                            _ => "special",
                        };
                        entries.push(json!({
                            "path": self.relative_display(&path),
                            "type": kind,
                        }));
                        if recursive && kind == "directory" && entry.file_name() != ".git" {
                            pending.push(path);
                        }
                    }
                    if entries.len() >= limit {
                        truncated |= !pending.is_empty();
                        break;
                    }
                }
                json!({ "entries": entries, "truncated": truncated })
            }
            "read_file" => {
                let path = self.resolve_path(
                    obj["path"].as_str().unwrap(),
                    Some(PathKind::File),
                    true,
                )?;
                let content = self.read_file_bytes(&path)?;
                let lines: Vec<&str> = splitlines_py(&content);
                let total = lines.len();
                let start = obj
                    .get("start_line")
                    .and_then(Value::as_u64)
                    .unwrap_or(1) as usize;
                let count = obj
                    .get("max_lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(200) as usize;
                let begin = start.saturating_sub(1).min(total);
                let end = begin.saturating_add(count).min(total);
                let formatted = lines[begin..end]
                    .iter()
                    .enumerate()
                    .map(|(idx, line)| format!("{}: {line}", start + idx))
                    .collect::<Vec<_>>()
                    .join("\n");
                json!({
                    "path": self.relative_display(&path),
                    "start_line": start,
                    "total_lines": total,
                    "content": formatted,
                    "truncated": end < total,
                })
            }
            "write_file" => {
                let path = self.resolve_path(
                    obj["path"].as_str().unwrap(),
                    Some(PathKind::File),
                    false,
                )?;
                let content = obj["content"].as_str().unwrap();
                let overwrite = obj
                    .get("overwrite")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.write_file_bytes(&path, content, overwrite)?
            }
            "edit_file" => {
                let path = self.resolve_path(
                    obj["path"].as_str().unwrap(),
                    Some(PathKind::File),
                    true,
                )?;
                let content = self.read_file_bytes(&path)?;
                let old = obj["old_text"].as_str().unwrap();
                let new = obj["new_text"].as_str().unwrap();
                if old.is_empty() {
                    return Err("old_text must not be empty".to_string());
                }
                let replace_all = obj
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let count = content.matches(old).count();
                if count == 0 || (count != 1 && !replace_all) {
                    return Err(format!(
                        "old_text matched {count} times; expected exactly one (or explicitly use replace_all)"
                    ));
                }
                let updated = content.replace(old, new);
                let mut res = self.write_file_bytes(&path, &updated, true)?;
                if let Some(m) = res.as_object_mut() {
                    m.insert("replacements".to_string(), json!(count));
                }
                res
            }
            "search_text" => {
                let path_val = obj.get("path").and_then(Value::as_str).unwrap_or(".");
                let path = self.resolve_path(path_val, None, true)?;
                let rg = self
                    .rg
                    .as_deref()
                    .ok_or_else(|| "ripgrep is not installed in the agent runtime".to_string())?;
                let limit = obj
                    .get("max_results")
                    .and_then(Value::as_u64)
                    .unwrap_or(100) as usize;

                let mut cmd = vec![
                    rg.to_string(),
                    "--line-number".to_string(),
                    "--with-filename".to_string(),
                    "--no-heading".to_string(),
                    "--color".to_string(),
                    "never".to_string(),
                    "--max-filesize".to_string(),
                    "1M".to_string(),
                    "--max-count".to_string(),
                    (limit + 1).to_string(),
                    "--glob".to_string(),
                    "!.git/**".to_string(),
                ];
                if !obj.get("regex").and_then(Value::as_bool).unwrap_or(false) {
                    cmd.push("--fixed-strings".to_string());
                }
                if !obj
                    .get("case_sensitive")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                {
                    cmd.push("--ignore-case".to_string());
                }
                if let Some(glob) = obj.get("glob").and_then(Value::as_str)
                    && !glob.is_empty()
                {
                    cmd.push("--glob".to_string());
                    cmd.push(glob.to_string());
                }
                cmd.push("--".to_string());
                cmd.push(obj["query"].as_str().unwrap().to_string());
                cmd.push(self.relative_display(&path));

                let mut res = run_process(&cmd, &self.root, 30.0, cancel);
                let out_str = res["output"].as_str().unwrap_or("").to_string();
                let lines: Vec<&str> = splitlines_py(&out_str);
                let joined = lines.iter().take(limit).copied().collect::<Vec<_>>().join("\n");
                let was_trunc = res["truncated"].as_bool().unwrap_or(false) || lines.len() > limit;
                let code = res["exit_code"].as_i64();
                is_error = !matches!(code, Some(0) | Some(1))
                    || res["timed_out"].as_bool().unwrap_or(false)
                    || res["cancelled"].as_bool().unwrap_or(false);
                if let Some(m) = res.as_object_mut() {
                    m.insert("output".to_string(), Value::String(joined));
                    m.insert("truncated".to_string(), Value::Bool(was_trunc));
                }
                res
            }
            "run_command" => {
                let cwd_val = obj.get("cwd").and_then(Value::as_str).unwrap_or(".");
                let cwd = self.resolve_path(cwd_val, Some(PathKind::Directory), true)?;
                let bash = self
                    .bash
                    .as_deref()
                    .ok_or_else(|| "bash is not installed in the agent runtime".to_string())?;
                let command_str = obj["command"].as_str().unwrap();
                if command_str.is_empty()
                    || command_str.contains('\0')
                    || command_str.chars().count() > 16384
                {
                    return Err("command must contain 1 to 16384 characters without NUL".to_string());
                }
                let timeout_secs = obj
                    .get("timeout_seconds")
                    .and_then(Value::as_f64)
                    .unwrap_or(60.0);
                let argv = vec![
                    bash.to_string(),
                    "--noprofile".to_string(),
                    "--norc".to_string(),
                    "-c".to_string(),
                    command_str.to_string(),
                ];
                let mut res = run_process(&argv, &cwd, timeout_secs, cancel);
                let code = res["exit_code"].as_i64();
                is_error = code != Some(0)
                    || res["timed_out"].as_bool().unwrap_or(false)
                    || res["cancelled"].as_bool().unwrap_or(false);
                if let Some(m) = res.as_object_mut() {
                    m.insert(
                        "cwd".to_string(),
                        Value::String(cwd.to_string_lossy().into_owned()),
                    );
                }
                res
            }
            _ => unreachable!(),
        };

        Ok(json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_string()),
            }],
            "isError": is_error,
        }))
    }
}

fn splitlines_py(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = s.lines().collect();
    // Note: `"a\n".splitlines()` in Python omits trailing empty line, matching `.lines()`,
    // while single line without `\n` returns 1 line cleanly.
    if lines.is_empty() && !s.is_empty() {
        lines.push(s);
    }
    lines
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return passwd_user().1;
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return passwd_user().1.join(rest);
    }
    PathBuf::from(raw)
}

/// Normalize lexically and resolve symlinks on the deepest existing prefix (matching `Path.resolve(strict=False)`).
fn resolve_non_strict(path: &Path) -> PathBuf {
    let normalized = lexical_normalize(path);
    if normalized.exists() {
        return fs::canonicalize(&normalized).unwrap_or(normalized);
    }
    let mut tail = Vec::new();
    let mut cur = normalized.as_path();
    while !cur.exists() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        match cur.parent() {
            Some(p) => cur = p,
            None => break,
        }
    }
    let mut base = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    base
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

fn which_bin(name: &str) -> Option<String> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}
