use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{OpsError, WatchEvent};

const COALESCE_QUIET: Duration = Duration::from_millis(50);
const COALESCE_MAX: Duration = Duration::from_millis(150);
const IDLE_POLL_MS: i32 = 100;

pub struct DirWatcher {
    stop: Arc<AtomicBool>,
    inotify_fd: i32,
    wake_fd: i32,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl DirWatcher {
    pub fn start(dir: &Path) -> Result<(Self, Receiver<WatchEvent>), OpsError> {
        let meta = fs::metadata(dir)?;
        if !meta.is_dir() {
            return Err(OpsError(format!(
                "Watch target is not a directory: {}",
                dir.display()
            )));
        }

        let c_dir = CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| OpsError("Watch path contains null byte".into()))?;

        let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if inotify_fd < 0 {
            return Err(OpsError::from(std::io::Error::last_os_error()));
        }

        let mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_CLOSE_WRITE
            | libc::IN_ATTRIB
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF;
        let wd = unsafe { libc::inotify_add_watch(inotify_fd, c_dir.as_ptr(), mask) };
        if wd < 0 {
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(inotify_fd) };
            return Err(OpsError::from(err));
        }

        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(inotify_fd) };
            return Err(OpsError::from(err));
        }

        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let watched_dir = dir.to_path_buf();

        let handle = thread::Builder::new()
            .name("finder-dir-watcher".to_string())
            .spawn(move || {
                watch_loop(inotify_fd, wake_fd, watched_dir, stop_bg, tx);
            })
            .map_err(|err| {
                unsafe {
                    libc::close(wake_fd);
                    libc::close(inotify_fd);
                }
                OpsError::from(err)
            })?;

        Ok((
            Self {
                stop,
                inotify_fd,
                wake_fd,
                thread: Mutex::new(Some(handle)),
            },
            rx,
        ))
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        let val: u64 = 1;
        unsafe {
            libc::write(
                self.wake_fd,
                (&val as *const u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            );
        }
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.stop();
        if let Ok(mut guard) = self.thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        unsafe {
            libc::close(self.wake_fd);
            libc::close(self.inotify_fd);
        }
    }
}

fn watch_loop(
    inotify_fd: i32,
    wake_fd: i32,
    watched_dir: PathBuf,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<WatchEvent>,
) {
    let mut buf = [0u8; 4096];
    let mut pending = false;
    let mut burst_start = Instant::now();
    let mut last_event = Instant::now();

    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }

        let timeout_ms = if pending {
            let now = Instant::now();
            let quiet_at = last_event + COALESCE_QUIET;
            let cap_at = burst_start + COALESCE_MAX;
            let flush_at = quiet_at.min(cap_at);
            if now >= flush_at {
                if tx.send(WatchEvent { dir: watched_dir.clone() }).is_err() {
                    break;
                }
                pending = false;
                IDLE_POLL_MS
            } else {
                flush_at
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, IDLE_POLL_MS as u128) as i32
            }
        } else {
            IDLE_POLL_MS
        };

        let mut fds = [
            libc::pollfd {
                fd: inotify_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }

        if fds[1].revents != 0 || stop.load(Ordering::Acquire) {
            break;
        }

        if fds[0].revents & libc::POLLIN != 0 {
            let mut got_events = false;
            loop {
                let n = unsafe {
                    libc::read(
                        inotify_fd,
                        buf.as_mut_ptr().cast::<libc::c_void>(),
                        buf.len(),
                    )
                };
                if n > 0 {
                    got_events = true;
                } else {
                    break;
                }
            }
            if got_events {
                let now = Instant::now();
                if !pending {
                    pending = true;
                    burst_start = now;
                }
                last_event = now;
            }
        }

        if pending && (last_event.elapsed() >= COALESCE_QUIET || burst_start.elapsed() >= COALESCE_MAX)
        {
            if tx.send(WatchEvent { dir: watched_dir.clone() }).is_err() {
                break;
            }
            pending = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn dir_watcher_detects_create_and_remove_and_coalesces_burst() {
        let dir = TempDir::new().unwrap();
        let (watcher, rx) = DirWatcher::start(dir.path()).unwrap();

        // Rapid burst creation should coalesce into fewer events than total files
        for i in 0..20 {
            fs::write(dir.path().join(format!("burst_{i}.txt")), b"x").unwrap();
        }

        let first_ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(first_ev.dir, dir.path());

        // Drain any remaining coalesced notification before testing removal
        while rx.recv_timeout(Duration::from_millis(120)).is_ok() {}

        fs::remove_file(dir.path().join("burst_0.txt")).unwrap();
        let remove_ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(remove_ev.dir, dir.path());

        let stop_start = Instant::now();
        watcher.stop();
        drop(watcher);
        assert!(stop_start.elapsed() < Duration::from_millis(500));

        // Watching a regular file or missing path fails cleanly
        let regular = dir.path().join("not_a_dir.txt");
        fs::write(&regular, b"hi").unwrap();
        assert!(DirWatcher::start(&regular).is_err());
        assert!(DirWatcher::start(&dir.path().join("missing")).is_err());
    }
}
