//! Pure `libc` POSIX PTY spawning, resize (`TIOCSWINSZ`), non-blocking master I/O, and clean reap.

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::ptr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    pub rows: u16,
    pub cols: u16,
    pub x_px: u16,
    pub y_px: u16,
}

impl Default for PtySize {
    fn default() -> Self {
        Self {
            rows: 24,
            cols: 80,
            x_px: 0,
            y_px: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PtyConfig {
    /// Explicit command + args (`-e` or `command =`). When `None`, launches user's login shell
    /// so `fish` executes `interactiveShellInit` (`fastfetch`).
    pub command: Option<Vec<String>>,
    pub working_dir: Option<PathBuf>,
    pub term: String,
    pub extra_env: Vec<(String, String)>,
    pub size: PtySize,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self {
            command: None,
            working_dir: None,
            term: "xterm-256color".to_string(),
            extra_env: Vec::new(),
            size: PtySize::default(),
        }
    }
}

pub struct Pty {
    master_fd: RawFd,
    child_pid: libc::pid_t,
    reaped: bool,
}

impl Pty {
    pub fn spawn(cfg: &PtyConfig) -> io::Result<Self> {
        let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        if master_fd < 0 {
            return Err(io::Error::last_os_error());
        }

        if unsafe { libc::grantpt(master_fd) } != 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::close(master_fd) };
            return Err(err);
        }
        if unsafe { libc::unlockpt(master_fd) } != 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::close(master_fd) };
            return Err(err);
        }

        let slave_name = unsafe {
            let mut buf = vec![0u8; 256];
            if libc::ptsname_r(master_fd, buf.as_mut_ptr() as *mut libc::c_char, buf.len()) != 0 {
                let err = io::Error::last_os_error();
                libc::close(master_fd);
                return Err(err);
            }
            CStr::from_ptr(buf.as_ptr() as *const libc::c_char).to_owned()
        };

        let slave_fd = unsafe { libc::open(slave_name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
        if slave_fd < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::close(master_fd) };
            return Err(err);
        }

        let ws = libc::winsize {
            ws_row: cfg.size.rows.max(1),
            ws_col: cfg.size.cols.max(1),
            ws_xpixel: cfg.size.x_px,
            ws_ypixel: cfg.size.y_px,
        };
        unsafe {
            libc::ioctl(slave_fd, libc::TIOCSWINSZ, &ws);
        }

        let (prog_c, argv_c) = build_argv(cfg.command.as_deref())?;
        let cwd_c = cfg
            .working_dir
            .as_ref()
            .filter(|p| p.is_dir())
            .and_then(|p| CString::new(p.as_os_str().as_bytes()).ok());

        let term_c = CString::new(format!("TERM={}", cfg.term)).unwrap_or_else(|_| {
            CString::new("TERM=xterm-256color").unwrap()
        });
        let colorterm_c = CString::new("COLORTERM=truecolor").unwrap();
        let term_prog_c = CString::new("TERM_PROGRAM=ringo-terminal").unwrap();
        let term_ver_c = CString::new(format!("TERM_PROGRAM_VERSION={}", env!("CARGO_PKG_VERSION"))).unwrap();
        let extra_env_c: Vec<(CString, CString)> = cfg
            .extra_env
            .iter()
            .filter_map(|(k, v)| Some((CString::new(k.as_str()).ok()?, CString::new(v.as_str()).ok()?)))
            .collect();

        let pid = unsafe { libc::fork() };
        if pid < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(slave_fd);
                libc::close(master_fd);
            }
            return Err(err);
        }

        if pid == 0 {
            // Child process
            unsafe {
                libc::close(master_fd);
                libc::setsid();
                libc::ioctl(slave_fd, libc::TIOCSCTTY, 0);
                libc::dup2(slave_fd, 0);
                libc::dup2(slave_fd, 1);
                libc::dup2(slave_fd, 2);
                if slave_fd > 2 {
                    libc::close(slave_fd);
                }

                // Restore default signal dispositions
                for sig in [
                    libc::SIGINT,
                    libc::SIGQUIT,
                    libc::SIGTERM,
                    libc::SIGCHLD,
                    libc::SIGPIPE,
                    libc::SIGHUP,
                    libc::SIGUSR1,
                    libc::SIGUSR2,
                    libc::SIGTSTP,
                    libc::SIGTTIN,
                    libc::SIGTTOU,
                ] {
                    libc::signal(sig, libc::SIG_DFL);
                }

                // Apply terminal environment variables
                libc::putenv(term_c.as_ptr() as *mut libc::c_char);
                libc::putenv(colorterm_c.as_ptr() as *mut libc::c_char);
                libc::putenv(term_prog_c.as_ptr() as *mut libc::c_char);
                libc::putenv(term_ver_c.as_ptr() as *mut libc::c_char);
                for (k, v) in &extra_env_c {
                    libc::setenv(k.as_ptr(), v.as_ptr(), 1);
                }

                if let Some(ref cwd) = cwd_c {
                    libc::chdir(cwd.as_ptr());
                }

                let mut ptrs: Vec<*const libc::c_char> =
                    argv_c.iter().map(|s| s.as_ptr()).collect();
                ptrs.push(ptr::null());
                libc::execvp(prog_c.as_ptr(), ptrs.as_ptr());
                libc::_exit(127);
            }
        }

        // Parent process
        unsafe {
            libc::close(slave_fd);
            let flags = libc::fcntl(master_fd, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(master_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }

        Ok(Self {
            master_fd,
            child_pid: pid,
            reaped: false,
        })
    }

    pub fn child_pid(&self) -> libc::pid_t {
        self.child_pid
    }

    pub fn master_fd(&self) -> RawFd {
        self.master_fd
    }

    pub fn dup_master_fd(&self) -> io::Result<RawFd> {
        let fd = unsafe { libc::dup(self.master_fd) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0 {
                    libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                }
            }
            Ok(fd)
        }
    }

    pub fn resize(&self, size: PtySize) -> io::Result<()> {
        let ws = libc::winsize {
            ws_row: size.rows.max(1),
            ws_col: size.cols.max(1),
            ws_xpixel: size.x_px,
            ws_ypixel: size.y_px,
        };
        if unsafe { libc::ioctl(self.master_fd, libc::TIOCSWINSZ, &ws) } != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn write_all_nonblock(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let n = unsafe {
                libc::write(
                    self.master_fd,
                    data.as_ptr() as *const libc::c_void,
                    data.len(),
                )
            };
            if n > 0 {
                data = &data[n as usize..];
            } else if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    // Brief poll so large pastes don't drop bytes.
                    let mut pfd = libc::pollfd {
                        fd: self.master_fd,
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    unsafe { libc::poll(&mut pfd, 1, 200) };
                    continue;
                }
                return Err(err);
            } else {
                break;
            }
        }
        Ok(())
    }

    pub fn try_wait(&mut self) -> Option<i32> {
        if self.reaped {
            return None;
        }
        let mut status: libc::c_int = 0;
        let res = unsafe { libc::waitpid(self.child_pid, &mut status, libc::WNOHANG) };
        if res == self.child_pid {
            self.reaped = true;
            if libc::WIFEXITED(status) {
                Some(libc::WEXITSTATUS(status))
            } else if libc::WIFSIGNALED(status) {
                Some(128 + libc::WTERMSIG(status))
            } else {
                Some(-1)
            }
        } else {
            None
        }
    }

    pub fn terminate(&mut self) {
        if self.reaped {
            return;
        }
        unsafe {
            libc::kill(self.child_pid, libc::SIGHUP);
        }
        let _ = self.try_wait();
    }
}

impl AsRawFd for Pty {
    fn as_raw_fd(&self) -> RawFd {
        self.master_fd
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if !self.reaped {
            unsafe {
                libc::kill(self.child_pid, libc::SIGHUP);
            }
            let _ = self.try_wait();
        }
        if self.master_fd >= 0 {
            unsafe {
                libc::close(self.master_fd);
            }
            self.master_fd = -1;
        }
    }
}

fn default_shell() -> String {
    if let Ok(sh) = std::env::var("SHELL") {
        if !sh.trim().is_empty() && std::path::Path::new(&sh).exists() {
            return sh;
        }
    }
    unsafe {
        let uid = libc::getuid();
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_shell.is_null() {
            let s = CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "/bin/sh".to_string()
}

fn build_argv(command: Option<&[String]>) -> io::Result<(CString, Vec<CString>)> {
    if let Some(cmd) = command.filter(|c| !c.is_empty()) {
        let prog = CString::new(cmd[0].as_str())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let argv = cmd
            .iter()
            .map(|a| CString::new(a.as_str()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e)))
            .collect::<io::Result<Vec<_>>>()?;
        Ok((prog, argv))
    } else {
        let shell = default_shell();
        let prog = CString::new(shell.as_str())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let base = std::path::Path::new(&shell)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("sh");
        // Prefix argv[0] with '-' so shell launches as an interactive login shell
        // (preserving fish interactiveShellInit / fastfetch).
        let arg0 = CString::new(format!("-{base}")).unwrap_or_else(|_| prog.clone());
        Ok((prog, vec![arg0]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn spawns_command_reads_output_resizes_and_reaps() {
        let cfg = PtyConfig {
            command: Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "printf 'hello-ringo-pty\\n'".to_string(),
            ]),
            working_dir: Some(PathBuf::from("/tmp")),
            size: PtySize { rows: 24, cols: 80, x_px: 0, y_px: 0 },
            ..Default::default()
        };
        let mut pty = Pty::spawn(&cfg).expect("spawn pty");
        pty.resize(PtySize { rows: 40, cols: 120, x_px: 1080, y_px: 760 })
            .expect("resize pty");

        let mut collected = Vec::new();
        let mut buf = [0u8; 1024];
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let n = unsafe { libc::read(pty.master_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                collected.extend_from_slice(&buf[..n as usize]);
                if String::from_utf8_lossy(&collected).contains("hello-ringo-pty") {
                    break;
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(
            String::from_utf8_lossy(&collected).contains("hello-ringo-pty"),
            "unexpected pty output: {:?}",
            String::from_utf8_lossy(&collected)
        );

        let wait_deadline = Instant::now() + Duration::from_secs(2);
        let mut status = None;
        while Instant::now() < wait_deadline {
            if let Some(s) = pty.try_wait() {
                status = Some(s);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(status, Some(0));
    }
}
