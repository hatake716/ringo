//! Stdio JSON-RPC 2.0 MCP server for `strata-workspace` (4-thread pool, max 8 pending, cancel & EOF safe).

use crate::workspace::{WORKSPACE_META_FIELD, Workspace, tools_list};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

pub const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const WORKER_COUNT: usize = 4;
const MAX_PENDING: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    Newline,
    ContentLength,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ReqId {
    Str(String),
    Num(i64),
}

impl ReqId {
    fn from_value(v: &Value) -> Option<Self> {
        if let Some(s) = v.as_str() {
            Some(Self::Str(s.to_string()))
        } else {
            v.as_i64().map(Self::Num)
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Str(s) => Value::String(s.clone()),
            Self::Num(n) => json!(n),
        }
    }
}

struct Task {
    rid: ReqId,
    params: Value,
    cancel: Arc<AtomicBool>,
}

struct PoolQueue {
    tasks: VecDeque<Task>,
    closed: bool,
}

pub struct McpServer {
    pending: Arc<Mutex<HashMap<ReqId, Arc<AtomicBool>>>>,
    output: Arc<Mutex<io::Stdout>>,
    framing: Arc<Mutex<Framing>>,
    queue: Arc<(Mutex<PoolQueue>, Condvar)>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl McpServer {
    pub fn new(workspace: Workspace) -> Self {
        let default_workspace = Arc::new(workspace);
        let pending: Arc<Mutex<HashMap<ReqId, Arc<AtomicBool>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let output = Arc::new(Mutex::new(io::stdout()));
        let framing = Arc::new(Mutex::new(Framing::Newline));
        let queue = Arc::new((
            Mutex::new(PoolQueue {
                tasks: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));

        let mut workers = Vec::with_capacity(WORKER_COUNT);
        for _ in 0..WORKER_COUNT {
            let ws = Arc::clone(&default_workspace);
            let pend = Arc::clone(&pending);
            let out = Arc::clone(&output);
            let frm = Arc::clone(&framing);
            let q = Arc::clone(&queue);
            workers.push(thread::spawn(move || {
                loop {
                    let task = {
                        let (lock, cvar) = &*q;
                        let mut guard = lock.lock().unwrap();
                        while guard.tasks.is_empty() && !guard.closed {
                            guard = cvar.wait(guard).unwrap();
                        }
                        if let Some(t) = guard.tasks.pop_front() {
                            t
                        } else {
                            break;
                        }
                    };
                    execute_task(&ws, &pend, &out, &frm, task);
                }
            }));
        }

        Self {
            pending,
            output,
            framing,
            queue,
            workers,
        }
    }

    fn send(&self, message: &Value) {
        let mode = *self.framing.lock().unwrap();
        let mut out = self.output.lock().unwrap();
        write_framed(&mut *out, mode, message);
    }

    fn send_error(&self, rid: Option<&Value>, code: i32, message: &str) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": rid.cloned().unwrap_or(Value::Null),
            "error": { "code": code, "message": message },
        }));
    }

    pub fn handle_message(&self, message: Value) {
        let Some(obj) = message.as_object() else {
            self.send_error(None, -32600, "Invalid JSON-RPC request");
            return;
        };
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            self.send_error(None, -32600, "Invalid JSON-RPC request");
            return;
        }
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            self.send_error(None, -32600, "Invalid JSON-RPC request");
            return;
        };

        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        if !params.is_object() {
            self.send_error(None, -32600, "Invalid request id or params");
            return;
        }

        let has_id = obj.contains_key("id");
        let rid = if has_id {
            let Some(parsed) = obj.get("id").and_then(ReqId::from_value) else {
                self.send_error(None, -32600, "Invalid request id or params");
                return;
            };
            Some(parsed)
        } else {
            None
        };

        let Some(rid) = rid else {
            if method == "notifications/cancelled"
                && let Some(req_id) = params.get("requestId").and_then(ReqId::from_value)
            {
                let cancel_opt = self.pending.lock().unwrap().get(&req_id).cloned();
                if let Some(cancel) = cancel_opt {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            return;
        };

        match method {
            "initialize" => {
                self.send(&json!({
                    "jsonrpc": "2.0",
                    "id": rid.to_value(),
                    "result": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "strata-workspace",
                            "version": "2.1.0",
                        },
                    },
                }));
            }
            "ping" => {
                self.send(&json!({
                    "jsonrpc": "2.0",
                    "id": rid.to_value(),
                    "result": {},
                }));
            }
            "tools/list" => {
                self.send(&json!({
                    "jsonrpc": "2.0",
                    "id": rid.to_value(),
                    "result": { "tools": tools_list() },
                }));
            }
            "tools/call" => {
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut guard = self.pending.lock().unwrap();
                    if guard.contains_key(&rid) || guard.len() >= MAX_PENDING {
                        drop(guard);
                        self.send_error(
                            Some(&rid.to_value()),
                            -32600,
                            "Duplicate request id or too many pending tools",
                        );
                        return;
                    }
                    guard.insert(rid.clone(), Arc::clone(&cancel));
                }
                let (lock, cvar) = &*self.queue;
                let mut qguard = lock.lock().unwrap();
                qguard.tasks.push_back(Task {
                    rid,
                    params,
                    cancel,
                });
                cvar.notify_one();
            }
            other => {
                self.send_error(
                    Some(&rid.to_value()),
                    -32601,
                    &format!("Unknown method: {other}"),
                );
            }
        }
    }

    pub fn close(mut self) {
        {
            let guard = self.pending.lock().unwrap();
            for cancel in guard.values() {
                cancel.store(true, Ordering::SeqCst);
            }
        }
        {
            let (lock, cvar) = &*self.queue;
            let mut qguard = lock.lock().unwrap();
            qguard.closed = true;
            cvar.notify_all();
        }
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

fn execute_task(
    default_workspace: &Arc<Workspace>,
    pending: &Arc<Mutex<HashMap<ReqId, Arc<AtomicBool>>>>,
    output: &Arc<Mutex<io::Stdout>>,
    framing: &Arc<Mutex<Framing>>,
    task: Task,
) {
    let Task {
        rid,
        params,
        cancel,
    } = task;

    let result = match run_task_inner(default_workspace, &params, &cancel) {
        Ok(res) => res,
        Err(msg) => json!({
            "content": [{ "type": "text", "text": msg }],
            "isError": true,
        }),
    };

    let mode = *framing.lock().unwrap();
    {
        let mut out = output.lock().unwrap();
        write_framed(
            &mut *out,
            mode,
            &json!({
                "jsonrpc": "2.0",
                "id": rid.to_value(),
                "result": result,
            }),
        );
    }
    pending.lock().unwrap().remove(&rid);
}

fn run_task_inner(
    default_workspace: &Workspace,
    params: &Value,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let pobj = params.as_object().ok_or_else(|| "params must be an object")?;
    let override_ws: Option<Workspace>;
    let target_ws = if let Some(meta_val) = pobj.get("_meta") {
        let meta = meta_val
            .as_object()
            .ok_or_else(|| "_meta must be an object".to_string())?;
        if let Some(sel_val) = meta.get(WORKSPACE_META_FIELD) {
            let selected = sel_val
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
                .ok_or_else(|| {
                    "selected workspace must be an existing absolute directory".to_string()
                })?;
            override_ws = Some(Workspace::new(Path::new(selected))?);
            override_ws.as_ref().unwrap()
        } else {
            default_workspace
        }
    } else {
        default_workspace
    };

    let name = pobj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "Unknown tool: None".to_string())?;
    let arguments = pobj.get("arguments").cloned().unwrap_or_else(|| json!({}));
    target_ws.call(name, &arguments, cancel)
}

fn write_framed<W: Write>(out: &mut W, framing: Framing, message: &Value) {
    let encoded = serde_json::to_string(message).unwrap_or_else(|_| "{}".to_string());
    let res = match framing {
        Framing::Newline => writeln!(out, "{encoded}").and_then(|_| out.flush()),
        Framing::ContentLength => {
            write!(out, "Content-Length: {}\r\n\r\n{}", encoded.len(), encoded)
                .and_then(|_| out.flush())
        }
    };
    let _ = res;
}

/// Read one JSON-RPC message (supporting both newline-delimited JSON and `Content-Length` headers).
pub fn read_message<R: BufRead>(
    reader: &mut R,
    detected_framing: &mut Option<Framing>,
) -> Result<Option<Result<Value, String>>, String> {
    let mut line_buf = Vec::new();
    loop {
        line_buf.clear();
        let n = read_bounded_line(reader, MAX_REQUEST_BYTES + 1, &mut line_buf)
            .map_err(|e| format!("I/O error: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        if n > MAX_REQUEST_BYTES {
            return Err("Request exceeds the size limit".to_string());
        }
        let line_str = match std::str::from_utf8(&line_buf) {
            Ok(s) => s,
            Err(_) => return Ok(Some(Err("Invalid JSON".to_string()))),
        };
        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            *detected_framing = Some(Framing::ContentLength);
            let len: usize = v
                .trim()
                .parse()
                .map_err(|_| "Invalid Content-Length".to_string())?;
            if len > MAX_REQUEST_BYTES {
                return Err("Request exceeds the size limit".to_string());
            }
            loop {
                line_buf.clear();
                let hn = read_bounded_line(reader, 8192, &mut line_buf)
                    .map_err(|e| format!("header read error: {e}"))?;
                if hn == 0 || line_buf == b"\r\n" || line_buf == b"\n" {
                    break;
                }
            }
            let mut body = vec![0u8; len];
            reader
                .read_exact(&mut body)
                .map_err(|e| format!("body read error: {e}"))?;
            let val = serde_json::from_slice(&body)
                .map_err(|_| "Invalid JSON".to_string());
            return Ok(Some(val));
        }

        if detected_framing.is_none() {
            *detected_framing = Some(Framing::Newline);
        }
        let val = serde_json::from_str(trimmed).map_err(|_| "Invalid JSON".to_string());
        return Ok(Some(val));
    }
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    limit: usize,
    out: &mut Vec<u8>,
) -> io::Result<usize> {
    let mut total = 0;
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            let allowed = limit.saturating_sub(total).min(take);
            out.extend_from_slice(&avail[..allowed]);
            reader.consume(allowed);
            total += allowed;
            return Ok(total);
        }
        let take = avail.len();
        let allowed = limit.saturating_sub(total).min(take);
        out.extend_from_slice(&avail[..allowed]);
        reader.consume(allowed);
        total += allowed;
        if total >= limit {
            return Ok(total);
        }
    }
}

/// Run the MCP stdio event loop until stdin EOF or fatal size limit error.
pub fn run_stdio_server(workspace: Workspace) -> i32 {
    let server = McpServer::new(workspace);
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut framing: Option<Framing> = None;

    loop {
        match read_message(&mut reader, &mut framing) {
            Ok(None) => break,
            Ok(Some(Ok(msg))) => {
                if let Some(f) = framing {
                    *server.framing.lock().unwrap() = f;
                }
                server.handle_message(msg);
            }
            Ok(Some(Err(err))) => {
                if let Some(f) = framing {
                    *server.framing.lock().unwrap() = f;
                }
                server.send_error(None, -32700, &err);
            }
            Err(limit_err) => {
                if let Some(f) = framing {
                    *server.framing.lock().unwrap() = f;
                }
                server.send_error(None, -32600, &limit_err);
                break;
            }
        }
    }

    server.close();
    0
}
