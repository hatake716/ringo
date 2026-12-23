//! `adb` と `scrcpy` の非同期サブプロセス操作 (`adb.py` 互換)。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;

use crate::core::{
    self, AdbDevice, ManualEndpoint, MdnsService, KEYGUARD_ARGS, DEVICE_NAME_ARGS, MODEL_PROPERTY,
};

pub fn adb_executable() -> String {
    std::env::var("ADB")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "adb".to_string())
}

pub fn scrcpy_executable() -> String {
    std::env::var("ANDROID_MIRRORING_SCRCPY")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "scrcpy".to_string())
}

pub fn log(msg: &str) {
    eprintln!("android-mirroring: {msg}");
}

#[derive(Debug, Clone)]
pub struct CommandResult {
    pub ok: bool,
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandResult {
    pub fn output(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr).trim().to_string()
    }
}

fn exit_status(proc: &gio::Subprocess) -> i32 {
    if proc.has_exited() {
        proc.exit_status()
    } else if proc.has_signaled() {
        -proc.term_sig()
    } else {
        -1
    }
}

pub fn run_command(
    argv: Vec<String>,
    timeout_ms: u64,
    log_argv: Option<Vec<String>>,
    cb: impl FnOnce(CommandResult) + 'static,
) {
    let refs: Vec<&OsStr> = argv.iter().map(|s| OsStr::new(s.as_str())).collect();
    let flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE;
    let proc = match gio::Subprocess::newv(&refs, flags) {
        Ok(p) => p,
        Err(err) => {
            let msg = err.message().to_string();
            glib::idle_add_local_once(move || {
                cb(CommandResult {
                    ok: false,
                    status: -1,
                    stdout: String::new(),
                    stderr: msg,
                });
            });
            return;
        }
    };

    let done = Rc::new(Cell::new(false));
    let timeout_src = if timeout_ms > 0 {
        let proc_c = proc.clone();
        let done_c = done.clone();
        let desc = log_argv.unwrap_or_else(|| argv.clone()).join(" ");
        Some(glib::timeout_add_local_once(
            Duration::from_millis(timeout_ms),
            move || {
                if !done_c.get() {
                    log(&format!("時間切れのため止めます: {desc}"));
                    proc_c.force_exit();
                }
            },
        ))
    } else {
        None
    };

    glib::spawn_future_local(async move {
        let res = proc.communicate_utf8_future(None).await;
        done.set(true);
        if let Some(src) = timeout_src {
            src.remove();
        }
        match res {
            Ok((out, err)) => {
                let status = exit_status(&proc);
                cb(CommandResult {
                    ok: status == 0,
                    status,
                    stdout: out.map(|g| g.to_string()).unwrap_or_default(),
                    stderr: err.map(|g| g.to_string()).unwrap_or_default(),
                });
            }
            Err(e) => {
                cb(CommandResult {
                    ok: false,
                    status: -1,
                    stdout: String::new(),
                    stderr: e.message().to_string(),
                });
            }
        }
    });
}

#[derive(Clone)]
pub struct Adb {
    pub executable: String,
}

impl Adb {
    pub fn new(exec: Option<String>) -> Self {
        Self {
            executable: exec.unwrap_or_else(adb_executable),
        }
    }

    pub fn run(
        &self,
        args: &[&str],
        timeout_ms: u64,
        log_args: Option<Vec<String>>,
        cb: impl FnOnce(CommandResult) + 'static,
    ) {
        let mut argv = vec![self.executable.clone()];
        argv.extend(args.iter().map(|s| (*s).to_string()));
        let full_log = log_args.map(|la| {
            let mut v = vec![self.executable.clone()];
            v.extend(la);
            v
        });
        run_command(argv, timeout_ms, full_log, cb);
    }

    pub fn devices(&self, cb: impl FnOnce(Vec<AdbDevice>, CommandResult) + 'static) {
        self.run(&["devices", "-l"], 15_000, None, move |r| {
            let devs = core::parse_adb_devices(&r.stdout);
            cb(devs, r);
        });
    }

    pub fn mdns_services(&self, cb: impl FnOnce(Vec<MdnsService>, CommandResult) + 'static) {
        self.run(&["mdns", "services"], 8_000, None, move |r| {
            let svcs = core::parse_mdns_services(&r.stdout);
            cb(svcs, r);
        });
    }

    pub fn getprop(&self, serial: &str, name: &str, cb: impl FnOnce(String) + 'static) {
        self.run(&["-s", serial, "shell", "getprop", name], 8_000, None, move |r| {
            cb(if r.ok { r.stdout.trim().to_string() } else { String::new() });
        });
    }

    pub fn device_name(&self, serial: &str, cb: impl FnOnce(String) + 'static) {
        let this = self.clone();
        let ser = serial.to_string();
        let mut args = vec!["-s", serial, "shell"];
        args.extend(DEVICE_NAME_ARGS);
        self.run(&args, 8_000, None, move |r| {
            let parsed = if r.ok {
                core::parse_device_name(&r.stdout)
            } else {
                String::new()
            };
            if !parsed.is_empty() {
                cb(parsed);
            } else {
                this.getprop(&ser, MODEL_PROPERTY, cb);
            }
        });
    }

    pub fn keyguard_showing(&self, serial: &str, cb: impl FnOnce(Option<bool>) + 'static) {
        let mut args = vec!["-s", serial, "shell"];
        args.extend(core::keyguard_cmd_args());
        let _ = KEYGUARD_ARGS; // keep ref aligned
        self.run(&args, 8_000, None, move |r| {
            cb(if r.ok {
                core::parse_keyguard_showing(&r.stdout)
            } else {
                None
            });
        });
    }

    pub fn shell(&self, serial: &str, args: &[String], cb: impl FnOnce(CommandResult) + 'static) {
        let mut full = vec!["-s", serial, "shell"];
        for a in args {
            full.push(a.as_str());
        }
        self.run(&full, 10_000, None, cb);
    }

    pub fn pair(&self, address: &str, password: &str, cb: impl FnOnce(CommandResult) + 'static) {
        self.run(
            &["pair", address, password],
            20_000,
            Some(vec!["pair".into(), address.into(), "······".into()]),
            cb,
        );
    }

    pub fn connect(&self, address: &str, cb: impl FnOnce(CommandResult) + 'static) {
        self.run(&["connect", address], 12_000, None, cb);
    }
}

// --- DeviceTracker ----------------------------------------------------------

type Listener = Rc<dyn Fn()>;

pub struct DeviceTracker {
    adb: Adb,
    pub devices: RefCell<Option<Vec<AdbDevice>>>,
    pub error: RefCell<String>,
    listeners: RefCell<Vec<(u64, Listener)>>,
    next_id: Cell<u64>,
    process: RefCell<Option<gio::Subprocess>>,
    cancellable: RefCell<Option<gio::Cancellable>>,
    retry_source: RefCell<Option<glib::SourceId>>,
    stopped: Cell<bool>,
}

impl DeviceTracker {
    pub fn new(adb: Adb) -> Rc<Self> {
        Rc::new(Self {
            adb,
            devices: RefCell::new(None),
            error: RefCell::new(String::new()),
            listeners: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
            process: RefCell::new(None),
            cancellable: RefCell::new(None),
            retry_source: RefCell::new(None),
            stopped: Cell::new(true),
        })
    }

    pub fn connect_changed(&self, f: impl Fn() + 'static) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        self.listeners.borrow_mut().push((id, Rc::new(f)));
        id
    }

    pub fn disconnect(&self, id: u64) {
        self.listeners.borrow_mut().retain(|(lid, _)| *lid != id);
    }

    fn emit_changed(&self) {
        let cbs: Vec<Listener> = self.listeners.borrow().iter().map(|(_, c)| c.clone()).collect();
        for cb in cbs {
            cb();
        }
    }

    pub fn start(self: &Rc<Self>) {
        self.stopped.set(false);
        self.spawn();
    }

    pub fn stop(&self) {
        self.stopped.set(true);
        if let Some(src) = self.retry_source.borrow_mut().take() {
            src.remove();
        }
        if let Some(c) = self.cancellable.borrow().as_ref() {
            c.cancel();
        }
        if let Some(p) = self.process.borrow_mut().take() {
            p.force_exit();
        }
    }

    fn spawn(self: &Rc<Self>) {
        let cancel = gio::Cancellable::new();
        *self.cancellable.borrow_mut() = Some(cancel.clone());
        let args = [
            OsStr::new(self.adb.executable.as_str()),
            OsStr::new("track-devices"),
            OsStr::new("-l"),
        ];
        let flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE;
        let proc = match gio::Subprocess::newv(&args, flags) {
            Ok(p) => p,
            Err(err) => {
                *self.error.borrow_mut() = err.message().to_string();
                *self.devices.borrow_mut() = Some(Vec::new());
                self.emit_changed();
                self.schedule_retry();
                return;
            }
        };
        *self.error.borrow_mut() = String::new();
        *self.process.borrow_mut() = Some(proc.clone());

        if let Some(stdout) = proc.stdout_pipe() {
            let this = self.clone();
            let cancel_r = cancel.clone();
            glib::spawn_future_local(async move {
                let mut buffer = Vec::new();
                while !cancel_r.is_cancelled() {
                    match stdout.read_bytes_future(4096, glib::Priority::DEFAULT).await {
                        Ok(bytes) => {
                            if bytes.is_empty() {
                                break;
                            }
                            buffer.extend_from_slice(&bytes);
                            let (frames, rest) = core::split_track_frames(&buffer);
                            buffer = rest;
                            if let Some(last) = frames.last() {
                                let txt = String::from_utf8_lossy(last);
                                *this.devices.borrow_mut() = Some(core::parse_adb_devices(&txt));
                                this.emit_changed();
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        let this2 = self.clone();
        let proc_wait = proc.clone();
        glib::spawn_future_local(async move {
            let _ = proc_wait.wait_future().await;
            let same = this2
                .process
                .borrow()
                .as_ref()
                .is_some_and(|p| p == &proc_wait);
            if same {
                *this2.process.borrow_mut() = None;
            }
            if !this2.stopped.get() {
                this2.schedule_retry();
            }
        });
    }

    fn schedule_retry(self: &Rc<Self>) {
        if self.stopped.get() || self.retry_source.borrow().is_some() {
            return;
        }
        let this = self.clone();
        let src = glib::timeout_add_local_once(Duration::from_millis(3000), move || {
            *this.retry_source.borrow_mut() = None;
            if !this.stopped.get() {
                this.spawn();
            }
        });
        *self.retry_source.borrow_mut() = Some(src);
    }
}

// --- ScrcpySession ----------------------------------------------------------

pub struct ScrcpyCallbacks {
    pub on_ready: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
    pub on_display_id: Rc<RefCell<Option<Rc<dyn Fn(i32)>>>>,
    pub on_exited: Rc<RefCell<Option<Rc<dyn Fn(i32, bool)>>>>,
}

impl Default for ScrcpyCallbacks {
    fn default() -> Self {
        Self {
            on_ready: Rc::new(RefCell::new(None)),
            on_display_id: Rc::new(RefCell::new(None)),
            on_exited: Rc::new(RefCell::new(None)),
        }
    }
}

pub struct ScrcpySession {
    pub kind: String,
    pub device: AdbDevice,
    pub argv: Vec<String>,
    pub environment: RefCell<HashMap<&'static str, Option<String>>>,
    pub tail: RefCell<VecDeque<String>>,
    pub is_ready: Cell<bool>,
    pub display_id: Cell<Option<i32>>,
    pub flex: Cell<bool>,
    pub facing: RefCell<String>,
    pub stopping: Cell<bool>,
    pub finished: Cell<bool>,
    pub callbacks: ScrcpyCallbacks,
    process: RefCell<Option<gio::Subprocess>>,
    kill_source: RefCell<Option<glib::SourceId>>,
}

impl ScrcpySession {
    pub fn new(
        kind: &str,
        device: AdbDevice,
        args: Vec<String>,
        environment: HashMap<&'static str, Option<String>>,
    ) -> Rc<Self> {
        let mut argv = vec![scrcpy_executable()];
        argv.extend(args);
        Rc::new(Self {
            kind: kind.to_string(),
            device,
            argv,
            environment: RefCell::new(environment),
            tail: RefCell::new(VecDeque::with_capacity(40)),
            is_ready: Cell::new(false),
            display_id: Cell::new(None),
            flex: Cell::new(false),
            facing: RefCell::new(String::new()),
            stopping: Cell::new(false),
            finished: Cell::new(false),
            callbacks: ScrcpyCallbacks::default(),
            process: RefCell::new(None),
            kill_source: RefCell::new(None),
        })
    }

    pub fn running(&self) -> bool {
        !self.finished.get()
    }

    pub fn start(self: &Rc<Self>) -> Result<(), glib::Error> {
        let launcher = gio::SubprocessLauncher::new(
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE,
        );
        for (k, v) in self.environment.borrow().iter() {
            match v {
                Some(val) => launcher.setenv(k, val, true),
                None => launcher.unsetenv(k),
            }
        }
        let quoted: Vec<String> = self.argv.iter().map(|a| glib::shell_quote(a).to_string_lossy().into_owned()).collect();
        log(&format!("起動: {}", quoted.join(" ")));
        let refs: Vec<&OsStr> = self.argv.iter().map(|s| OsStr::new(s.as_str())).collect();
        let proc = launcher.spawn(&refs)?;
        *self.process.borrow_mut() = Some(proc.clone());

        if let Some(stdout) = proc.stdout_pipe() {
            let dis = gio::DataInputStream::new(&stdout);
            let this = self.clone();
            glib::spawn_future_local(async move {
                while let Ok(Some(line_gstr)) = dis.read_line_utf8_future(glib::Priority::DEFAULT).await {
                    let line = line_gstr.to_string();
                    eprintln!("[scrcpy {}] {}", this.kind, line);
                    {
                        let mut tail = this.tail.borrow_mut();
                        if tail.len() >= 40 {
                            tail.pop_front();
                        }
                        tail.push_back(line.clone());
                    }
                    if this.display_id.get().is_none() {
                        if let Some(did) = core::parse_new_display_id(&line) {
                            this.display_id.set(Some(did));
                            if let Some(cb) = this.callbacks.on_display_id.borrow().as_ref() {
                                cb(did);
                            }
                        }
                    }
                    if !this.is_ready.get() && core::scrcpy_ready(&line, &this.kind) {
                        this.is_ready.set(true);
                        if let Some(cb) = this.callbacks.on_ready.borrow().as_ref() {
                            cb();
                        }
                    }
                }
            });
        }

        let this2 = self.clone();
        let proc_w = proc;
        glib::spawn_future_local(async move {
            let _ = proc_w.wait_future().await;
            this2.finished.set(true);
            if let Some(src) = this2.kill_source.borrow_mut().take() {
                src.remove();
            }
            let status = exit_status(&proc_w);
            let stopped = this2.stopping.get();
            log(&format!(
                "scrcpy ({}) が終了しました: status={} stopped={}",
                this2.kind, status, stopped
            ));
            let this3 = this2.clone();
            glib::timeout_add_local_once(Duration::from_millis(150), move || {
                if let Some(cb) = this3.callbacks.on_exited.borrow().as_ref() {
                    cb(status, stopped);
                }
            });
        });
        Ok(())
    }

    pub fn fail_to_start(self: &Rc<Self>, msg: &str) {
        log(&format!("scrcpy を起動できませんでした: {msg}"));
        {
            let mut t = self.tail.borrow_mut();
            if t.len() >= 40 {
                t.pop_front();
            }
            t.push_back(format!("ERROR: {msg}"));
        }
        self.finished.set(true);
        let this = self.clone();
        glib::idle_add_local_once(move || {
            if let Some(cb) = this.callbacks.on_exited.borrow().as_ref() {
                cb(core::SCRCPY_EXIT_FAILURE, false);
            }
        });
    }

    pub fn stop(self: &Rc<Self>) {
        if self.finished.get() {
            return;
        }
        self.stopping.set(true);
        let proc_opt = self.process.borrow().clone();
        let Some(proc) = proc_opt else {
            self.finished.set(true);
            let this = self.clone();
            glib::idle_add_local_once(move || {
                if let Some(cb) = this.callbacks.on_exited.borrow().as_ref() {
                    cb(0, true);
                }
            });
            return;
        };
        proc.send_signal(libc::SIGTERM);
        if self.kill_source.borrow().is_none() {
            let this = self.clone();
            let src = glib::timeout_add_local_once(Duration::from_millis(5000), move || {
                *this.kill_source.borrow_mut() = None;
                if !this.finished.get() {
                    if let Some(p) = this.process.borrow().as_ref() {
                        log("scrcpy が SIGTERM で止まらないので強制終了します");
                        p.force_exit();
                    }
                }
            });
            *self.kill_source.borrow_mut() = Some(src);
        }
    }
}

// --- WirelessPairing --------------------------------------------------------

pub struct WirelessPairing {
    adb: Adb,
    pub name: String,
    pub password: String,
    pub qr_text: String,
    timer: RefCell<Option<glib::SourceId>>,
    busy: Cell<bool>,
    active: Cell<bool>,
    guid: RefCell<String>,
    host: RefCell<String>,
    attempts: Cell<u32>,
    connecting_to: RefCell<String>,
    pub on_status: RefCell<Option<Rc<dyn Fn(&str, &str)>>>,
    pub on_connected: RefCell<Option<Rc<dyn Fn(&str)>>>,
}

impl WirelessPairing {
    pub fn new(adb: Adb) -> Rc<Self> {
        let (name, password) = core::make_pairing_credentials();
        let qr_text = core::pairing_qr_text(&name, &password);
        Rc::new(Self {
            adb,
            name,
            password,
            qr_text,
            timer: RefCell::new(None),
            busy: Cell::new(false),
            active: Cell::new(false),
            guid: RefCell::new(String::new()),
            host: RefCell::new(String::new()),
            attempts: Cell::new(0),
            connecting_to: RefCell::new(String::new()),
            on_status: RefCell::new(None),
            on_connected: RefCell::new(None),
        })
    }

    fn emit_status(&self, kind: &str, msg: &str) {
        if let Some(cb) = self.on_status.borrow().as_ref() {
            cb(kind, msg);
        }
    }

    fn emit_connected(&self, serial: &str) {
        if let Some(cb) = self.on_connected.borrow().as_ref() {
            cb(serial);
        }
    }

    pub fn start(self: &Rc<Self>) {
        self.active.set(true);
        self.emit_status("waiting", "スマートフォンでの読み取りを待っています…");
        self.poll_once();
        let this = self.clone();
        let src = glib::timeout_add_local(Duration::from_millis(2000), move || {
            if !this.active.get() {
                *this.timer.borrow_mut() = None;
                return glib::ControlFlow::Break;
            }
            this.poll_once();
            glib::ControlFlow::Continue
        });
        *self.timer.borrow_mut() = Some(src);
    }

    pub fn cancel(&self) {
        self.active.set(false);
        if let Some(src) = self.timer.borrow_mut().take() {
            src.remove();
        }
    }

    fn poll_once(self: &Rc<Self>) {
        if !self.active.get() || self.busy.get() {
            return;
        }
        self.busy.set(true);
        let this = self.clone();
        self.adb.mdns_services(move |services, res| {
            this.busy.set(false);
            if !this.active.get() || !this.guid.borrow().is_empty() || !this.host.borrow().is_empty() {
                return;
            }
            let out = res.output().to_lowercase();
            if out.contains("mdns is not supported")
                || (out.contains("unknown host service") && out.contains("mdns:"))
            {
                this.cancel();
                this.emit_status(
                    "error",
                    "Wi-Fi 検出 (mDNS) に対応した adb が必要です。Android SDK Platform-Tools の adb に切り替え、adb サーバーを再起動してください。",
                );
                return;
            }
            if !res.ok && services.is_empty() {
                this.emit_status(
                    "waiting",
                    "adb の mDNS 検出が応答しません。読み取りを待っています…",
                );
                return;
            }
            let Some(svc) = core::find_pairing_service(&services, &this.name) else {
                return;
            };
            if let Some(src) = this.timer.borrow_mut().take() {
                src.remove();
            }
            *this.host.borrow_mut() = svc.host();
            this.emit_status("pairing", "ペアリングしています…");
            let addr = svc.address.clone();
            let pwd = this.password.clone();
            let this2 = this.clone();
            this.adb.pair(&addr, &pwd, move |pr| {
                if !this2.active.get() {
                    return;
                }
                let parsed = core::parse_pair_output(&pr.output());
                if !parsed.ok {
                    this2.active.set(false);
                    this2.emit_status(
                        "error",
                        &format!("ペアリングできませんでした: {}", parsed.message),
                    );
                    return;
                }
                *this2.guid.borrow_mut() = parsed.guid;
                this2.attempts.set(0);
                this2.emit_status("connecting", "接続しています…");
                this2.check_connected();
            });
        });
    }

    fn check_connected(self: &Rc<Self>) {
        if !self.active.get() {
            return;
        }
        let this = self.clone();
        self.adb.devices(move |devices, _| {
            if !this.active.get() {
                return;
            }
            let guid = this.guid.borrow().clone();
            let host = this.host.borrow().clone();
            if let Some(dev) = core::match_paired_device(&devices, &guid, &host) {
                this.active.set(false);
                this.emit_connected(&dev.serial);
                return;
            }
            let next_attempt = this.attempts.get() + 1;
            this.attempts.set(next_attempt);
            if next_attempt > 20 {
                this.active.set(false);
                this.emit_status(
                    "error",
                    "ペアリングはできましたが、接続できませんでした。ワイヤレス デバッグがオンのままか確認してください。",
                );
                return;
            }
            let this2 = this.clone();
            this.adb.mdns_services(move |services, _| {
                if !this2.active.get() {
                    return;
                }
                let g = this2.guid.borrow().clone();
                let h = this2.host.borrow().clone();
                let prev = this2.connecting_to.borrow().clone();
                let Some(svc) = core::match_connect_service(&services, &g, &h) else {
                    let t3 = this2.clone();
                    glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                        t3.check_connected();
                    });
                    return;
                };
                if svc.address == prev {
                    let t3 = this2.clone();
                    glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                        t3.check_connected();
                    });
                    return;
                }
                let addr = svc.address.clone();
                *this2.connecting_to.borrow_mut() = addr.clone();
                let t3 = this2.clone();
                this2.adb.connect(&addr, move |cr| {
                    if !t3.active.get() {
                        return;
                    }
                    if !core::parse_connect_output(&cr.output()) {
                        *t3.connecting_to.borrow_mut() = String::new();
                    }
                    let t4 = t3.clone();
                    glib::timeout_add_local_once(Duration::from_millis(500), move || {
                        t4.check_connected();
                    });
                });
            });
        });
    }
}

// --- ManualConnection -------------------------------------------------------

pub struct ManualConnection {
    adb: Adb,
    pub target: RefCell<Option<ManualEndpoint>>,
    generation: Cell<u64>,
    running: Cell<bool>,
    pub on_status: RefCell<Option<Rc<dyn Fn(&str, &str)>>>,
    pub on_connected: RefCell<Option<Rc<dyn Fn(&str)>>>,
}

impl ManualConnection {
    pub fn new(adb: Adb) -> Rc<Self> {
        Rc::new(Self {
            adb,
            target: RefCell::new(None),
            generation: Cell::new(0),
            running: Cell::new(false),
            on_status: RefCell::new(None),
            on_connected: RefCell::new(None),
        })
    }

    fn emit_status(&self, kind: &str, msg: &str) {
        if let Some(cb) = self.on_status.borrow().as_ref() {
            cb(kind, msg);
        }
    }

    fn emit_connected(&self, serial: &str) {
        if let Some(cb) = self.on_connected.borrow().as_ref() {
            cb(serial);
        }
    }

    pub fn start(self: &Rc<Self>, target: ManualEndpoint) {
        if self.running.get() {
            return;
        }
        self.running.set(true);
        *self.target.borrow_mut() = Some(target.clone());
        let gen = self.generation.get();
        if target.pairing_code.is_empty() {
            self.connect_step(gen, 0);
            return;
        }
        self.emit_status("pairing", "ペアリングしています…");
        let ep = target.pair_endpoint().unwrap_or_else(|| target.endpoint());
        let code = target.pairing_code.clone();
        let this = self.clone();
        self.adb.pair(&ep, &code, move |res| {
            if this.generation.get() != gen {
                return;
            }
            let parsed = core::parse_pair_output(&res.output());
            if !parsed.ok {
                this.running.set(false);
                this.emit_status(
                    "error",
                    &format!(
                        "ペアリングできませんでした: {} ペア設定用ポートと 6 桁のコードは、「ペア設定用のコードでデバイスをペア設定」画面に出るものです (接続用ポートとは別の番号です)。",
                        parsed.message
                    ),
                );
                return;
            }
            this.connect_step(this.generation.get(), 0);
        });
    }

    pub fn cancel(&self) {
        self.generation.set(self.generation.get() + 1);
        self.running.set(false);
    }

    fn connect_step(self: &Rc<Self>, gen: u64, attempt: u32) {
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        let ep = target.endpoint();
        self.emit_status("connecting", &format!("{ep} に接続しています…"));
        let this = self.clone();
        let ep_connect = ep.clone();
        self.adb.connect(&ep_connect, move |res| {
            if this.generation.get() != gen {
                return;
            }
            if !core::parse_connect_output(&res.output()) {
                if attempt + 1 < 3 {
                    let t2 = this.clone();
                    glib::timeout_add_local_once(Duration::from_millis(800), move || {
                        if t2.generation.get() == gen {
                            t2.connect_step(gen, attempt + 1);
                        }
                    });
                    return;
                }
                this.running.set(false);
                this.emit_status(
                    "error",
                    &format!(
                        "{ep} に接続できませんでした。次を確かめてください: 接続用ポートは「ワイヤレス デバッグ」画面のポート番号ですか (ペア設定用ポートと取り違えていませんか)。スマートフォンの「ワイヤレス デバッグ」はオンのままですか。この PC とスマートフォンの両方で Tailscale が接続済みになっていますか (Tailscale 上で通信が許可されていますか)。"
                    ),
                );
                return;
            }
            let resolved = core::connect_resolved_host(&res.output(), target.port);
            this.confirm_step(gen, 0, resolved);
        });
    }

    fn confirm_step(self: &Rc<Self>, gen: u64, attempt: u32, connected_host: String) {
        let this = self.clone();
        self.adb.devices(move |devices, _| {
            if this.generation.get() != gen {
                return;
            }
            let Some(target) = this.target.borrow().clone() else {
                return;
            };
            if let Some(dev) = core::match_endpoint_device(&devices, &target.host, target.port, &connected_host) {
                this.running.set(false);
                this.emit_connected(&dev.serial);
                return;
            }
            if attempt + 1 >= 8 {
                this.running.set(false);
                this.emit_status(
                    "error",
                    &format!(
                        "接続しようとした {} が端末の一覧に出てきません。スマートフォンの「ワイヤレス デバッグ」はオンのままですか。画面に表示されているポート番号は変わっていないか確かめてください。",
                        target.endpoint()
                    ),
                );
                return;
            }
            let t2 = this.clone();
            glib::timeout_add_local_once(Duration::from_millis(600), move || {
                if t2.generation.get() == gen {
                    t2.confirm_step(gen, attempt + 1, connected_host);
                }
            });
        });
    }
}
