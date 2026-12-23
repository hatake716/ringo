//! Subreaper supervisor and bounded non-blocking command runner for `run_command` and `search_text`.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const PR_SET_CHILD_SUBREAPER: libc::c_int = 36;

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_stop_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

fn ignore_stop_signals() {
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
        libc::signal(libc::SIGINT, libc::SIG_IGN);
    }
}

fn cleanup_descendants(own_pid: i32) {
    for _ in 0..10 {
        let mut parents: HashMap<i32, i32> = HashMap::new();
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                let Ok(pid) = name_str.parse::<i32>() else {
                    continue;
                };
                if let Ok(stat_raw) = fs::read_to_string(entry.path().join("stat"))
                    && let Some((_, tail)) = stat_raw.rsplit_once(") ")
                {
                    let mut fields = tail.split_whitespace();
                    let _state = fields.next();
                    if let Some(ppid_str) = fields.next()
                        && let Ok(ppid) = ppid_str.parse::<i32>()
                    {
                        parents.insert(pid, ppid);
                    }
                }
            }
        }

        let mut children: HashSet<i32> = HashSet::new();
        let mut frontier: HashSet<i32> = [own_pid].into_iter().collect();
        while !frontier.is_empty() {
            let mut next = HashSet::new();
            for (&pid, &parent) in &parents {
                if frontier.contains(&parent) && !children.contains(&pid) {
                    next.insert(pid);
                }
            }
            children.extend(&next);
            frontier = next;
        }

        for &pid in &children {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }

        loop {
            let mut status: libc::c_int = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 {
                break;
            }
        }

        if children.is_empty() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Entrypoint for `--supervise <json-argv>`: becomes a Linux child subreaper, runs `argv`,
/// and guarantees all orphaned or session-detached descendants are reaped on exit or signal.
pub fn supervise(json_argv: &str) -> i32 {
    let argv: Vec<String> = match serde_json::from_str::<Vec<String>>(json_argv) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!("strata-agent: invalid --supervise argv");
            return 2;
        }
    };

    if unsafe { libc::prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        eprintln!("strata-agent: could not create command supervisor");
        return 1;
    }
    let own_pid = unsafe { libc::getpid() };
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    install_signal_handlers();

    let mut child = match Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("strata-agent: failed to start {}: {e}", argv[0]);
            cleanup_descendants(own_pid);
            return 127;
        }
    };

    let code = loop {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            ignore_stop_signals();
            cleanup_descendants(own_pid);
            return 128 + libc::SIGTERM;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                use std::os::unix::process::ExitStatusExt;
                break status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
            }
            Ok(None) => thread::sleep(Duration::from_millis(15)),
            Err(_) => break 1,
        }
    };

    cleanup_descendants(own_pid);
    code
}

fn terminate_group(child: &mut Child) {
    let pgid = child.id() as libc::pid_t;
    unsafe {
        libc::killpg(pgid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
    let _ = child.wait();
}

fn set_nonblocking(fd: libc::c_int) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn append_bounded(output: &mut Vec<u8>, truncated: &mut bool, chunk: &[u8]) {
    let remaining = MAX_OUTPUT_BYTES.saturating_sub(output.len());
    let take = chunk.len().min(remaining);
    output.extend_from_slice(&chunk[..take]);
    if chunk.len() > remaining {
        *truncated = true;
    }
}

/// Execute `argv` inside the subreaper supervisor with `cwd`, timeout, cancel flag, and 64 KiB cap.
pub fn run_process(
    argv: &[String],
    cwd: &Path,
    timeout_secs: f64,
    cancel: &AtomicBool,
) -> Value {
    if cancel.load(Ordering::SeqCst) {
        return json!({
            "exit_code": Value::Null,
            "output": "",
            "timed_out": false,
            "cancelled": true,
            "truncated": false,
        });
    }

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            return json!({
                "exit_code": 1,
                "output": format!("failed resolving supervisor binary: {e}"),
                "timed_out": false,
                "cancelled": false,
                "truncated": false,
            });
        }
    };
    let encoded_argv = serde_json::to_string(argv).unwrap_or_else(|_| "[]".to_string());

    let (pipe_r, pipe_w) = match os_pipe_pair() {
        Ok(p) => p,
        Err(e) => {
            return json!({
                "exit_code": 1,
                "output": format!("failed creating output pipe: {e}"),
                "timed_out": false,
                "cancelled": false,
                "truncated": false,
            });
        }
    };

    let pipe_w_err = match pipe_w.try_clone() {
        Ok(f) => f,
        Err(e) => {
            return json!({
                "exit_code": 1,
                "output": format!("failed cloning output pipe: {e}"),
                "timed_out": false,
                "cancelled": false,
                "truncated": false,
            });
        }
    };

    let mut cmd = Command::new(&exe);
    cmd.args(["--supervise", &encoded_argv])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(pipe_w))
        .stderr(Stdio::from(pipe_w_err));

    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json!({
                "exit_code": 127,
                "output": format!("failed spawning command supervisor: {e}"),
                "timed_out": false,
                "cancelled": false,
                "truncated": false,
            });
        }
    };
    // Close write ends in parent so EOF happens when writers exit.
    drop(cmd);

    let mut reader = pipe_r;
    let fd = reader.as_raw_fd();
    set_nonblocking(fd);

    let mut output: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut cancelled;
    let mut timed_out;
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.max(0.001));
    let mut pipe_eof = false;
    let mut buf = [0u8; 65536];

    loop {
        if !pipe_eof {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN | libc::POLLHUP,
                revents: 0,
            };
            unsafe { libc::poll(&mut pfd, 1, 50) };
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        pipe_eof = true;
                        break;
                    }
                    Ok(n) => append_bounded(&mut output, &mut truncated, &buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        pipe_eof = true;
                        break;
                    }
                }
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }

        cancelled = cancel.load(Ordering::SeqCst);
        timed_out = Instant::now() >= deadline;
        let exited = matches!(child.try_wait(), Ok(Some(_)));
        if cancelled || timed_out || exited {
            break;
        }
    }

    terminate_group(&mut child);

    // Drain any buffered output after process group & descendants are stopped.
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => append_bounded(&mut output, &mut truncated, &buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }

    use std::os::unix::process::ExitStatusExt;
    let exit_code = child
        .try_wait()
        .ok()
        .flatten()
        .map(|s| s.code().unwrap_or_else(|| -s.signal().unwrap_or(1)));

    let mut text = String::from_utf8_lossy(&output).into_owned();
    if truncated {
        text.push_str(&format!("\n[output truncated after {MAX_OUTPUT_BYTES} bytes]"));
    }

    json!({
        "exit_code": exit_code,
        "output": text,
        "timed_out": timed_out,
        "cancelled": cancelled,
        "truncated": truncated,
    })
}

fn os_pipe_pair() -> std::io::Result<(fs::File, fs::File)> {
    use std::os::unix::io::FromRawFd;
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { (fs::File::from_raw_fd(fds[0]), fs::File::from_raw_fd(fds[1])) })
}
