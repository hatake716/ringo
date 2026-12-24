//! Shared bounded subprocess helpers with timeout and process-group cleanup.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum CmdError {
    NotFound(String),
    Timeout,
    Spawn(String),
}

impl std::fmt::Display for CmdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(s) => write!(f, "not found: {s}"),
            Self::Timeout => write!(f, "timed out"),
            Self::Spawn(s) => f.write_str(s),
        }
    }
}

pub struct CmdOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

fn read_bounded(mut reader: impl Read, max_bytes: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remain = max_bytes.saturating_sub(buf.len());
                if remain > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remain)]);
                }
                if buf.len() >= max_bytes {
                    break;
                }
            }
        }
    }
    buf
}

pub fn kill_process_group(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    if pid > 0 {
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn run_command_timeout(
    program: &str,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    cwd: Option<&Path>,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<CmdOutput, CmdError> {
    run_command_timeout_env(program, args, stdin_bytes, cwd, timeout, max_output_bytes, &[], &[])
}

#[allow(clippy::too_many_arguments)]
pub fn run_command_timeout_env(
    program: &str,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    cwd: Option<&Path>,
    timeout: Duration,
    max_output_bytes: usize,
    env_set: &[(&str, &str)],
    env_remove: &[&str],
) -> Result<CmdOutput, CmdError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for k in env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in env_set {
        cmd.env(k, v);
    }
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(CmdError::NotFound(e.to_string()));
        }
        Err(e) => return Err(CmdError::Spawn(e.to_string())),
    };

    if let Some(data) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(data);
        }
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        stdout_pipe
            .map(|r| read_bounded(r, max_output_bytes))
            .unwrap_or_default()
    });
    let err_handle = std::thread::spawn(move || {
        stderr_pipe
            .map(|r| read_bounded(r, max_output_bytes))
            .unwrap_or_default()
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(1),
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_group(&mut child);
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(CmdError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                kill_process_group(&mut child);
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(CmdError::Spawn(e.to_string()));
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(CmdOutput {
        status,
        stdout,
        stderr,
    })
}
