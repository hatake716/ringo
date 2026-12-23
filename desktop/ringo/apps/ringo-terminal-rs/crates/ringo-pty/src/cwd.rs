//! Queries foreground process group CWD via `tcgetpgrp` + `/proc/<pid>/cwd`.

use std::os::unix::io::RawFd;
use std::path::PathBuf;

pub fn foreground_cwd(master_fd: RawFd, fallback_pid: libc::pid_t) -> Option<PathBuf> {
    let fg_pgid = unsafe { libc::tcgetpgrp(master_fd) };
    if fg_pgid > 0 {
        if let Ok(p) = std::fs::read_link(format!("/proc/{fg_pgid}/cwd")) {
            return Some(p);
        }
    }
    if fallback_pid > 0 {
        if let Ok(p) = std::fs::read_link(format!("/proc/{fallback_pid}/cwd")) {
            return Some(p);
        }
    }
    None
}
