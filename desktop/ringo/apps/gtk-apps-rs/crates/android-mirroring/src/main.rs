//! Android ミラーリング — macOS 風 iPhone ミラーリング＆連係カメラ (`android_mirroring.py` 互換)。

mod adb;
mod autoconnect;
mod core;
mod ui;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use app_common::validate_css;
use common_glass as glass;

use crate::adb::{Adb, DeviceTracker, ScrcpySession, log};
use crate::autoconnect::TailscaleProfile;
use crate::core::{
    AdbDevice, APP_ID, BORDERLESS, CAMERA_CARD_LABEL, CAMERA_FACINGS, FREE_ASPECT, KEEP_ACTIVE,
    KEYBOARD_MODE, POWER_OFF_ON_CLOSE, TURN_SCREEN_OFF, WINDOW_TITLE,
};
use crate::ui::{ConnectingWindow, OnboardingWindow, STYLE_CSS};

const INACTIVITY_TIMEOUT_MS: u32 = 10_000;
const FOCUS_WAIT_MS: u64 = 400;
const CONNECTING_MAX_MS: u64 = 8_000;

fn facing_label(f: &str) -> &'static str {
    match f {
        "back" => "背面",
        "front" => "前面",
        _ => "",
    }
}

fn prefs_path() -> PathBuf {
    glib::user_config_dir()
        .join("android-mirroring")
        .join("state.json")
}

#[derive(Debug, Clone)]
struct Prefs {
    flex: bool,
    camera_facing: String,
    last_endpoint: String,
    tailscale_device: Option<TailscaleProfile>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            flex: false,
            camera_facing: "back".to_string(),
            last_endpoint: String::new(),
            tailscale_device: None,
        }
    }
}

fn load_prefs() -> Prefs {
    let p = prefs_path();
    let Ok(text) = fs::read_to_string(&p) else {
        return Prefs::default();
    };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str(&text) else {
        return Prefs::default();
    };
    let flex = map.get("flex").and_then(|v| v.as_bool()).unwrap_or(false);
    let facing = map
        .get("camera_facing")
        .and_then(|v| v.as_str())
        .filter(|s| CAMERA_FACINGS.contains(s))
        .unwrap_or("back")
        .to_string();
    let last_endpoint = map
        .get("last_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let tailscale_device = autoconnect::validate_profile_value(map.get("tailscale_device"));
    Prefs {
        flex,
        camera_facing: facing,
        last_endpoint,
        tailscale_device,
    }
}

fn save_prefs(prefs: &Prefs) {
    let p = prefs_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let val = serde_json::json!({
        "flex": prefs.flex,
        "camera_facing": prefs.camera_facing,
        "last_endpoint": prefs.last_endpoint,
        "tailscale_device": prefs.tailscale_device,
    });
    let tmp = p.with_extension("tmp");
    if let Ok(json_s) = serde_json::to_string_pretty(&val) {
        if fs::write(&tmp, json_s).is_ok() {
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
            let _ = fs::rename(&tmp, &p);
        }
    }
}

fn writable_check(path: &str) -> bool {
    let c = std::ffi::CString::new(path).ok();
    c.is_some_and(|cs| unsafe { libc::access(cs.as_ptr(), libc::W_OK) == 0 })
}

type AutoCallback = Box<dyn FnOnce(Option<AdbDevice>, Option<String>)>;

struct MirroringAppState {
    app: adw::Application,
    holds: RefCell<Vec<gio::ApplicationHoldGuard>>,
    prefs: RefCell<Prefs>,
    adb: Adb,
    tracker: Rc<DeviceTracker>,
    mirror: RefCell<Option<Rc<ScrcpySession>>>,
    camera: RefCell<Option<Rc<ScrcpySession>>>,
    onboarding: RefCell<Option<Rc<OnboardingWindow>>>,
    connecting: RefCell<Option<Rc<ConnectingWindow>>>,
    pending_mirror: Cell<bool>,
    pending_camera: Cell<bool>,
    pending_start_app: RefCell<Option<String>>,
    restart_mirror: Cell<bool>,
    restart_camera: Cell<bool>,
    names: RefCell<HashMap<String, String>>,
    name_serial: RefCell<Option<String>>,
    auto_stop: RefCell<Option<Arc<AtomicBool>>>,
    auto_window: RefCell<Option<Rc<ConnectingWindow>>>,
    auto_callbacks: RefCell<Vec<AutoCallback>>,
    learn_generation: Cell<u64>,
}

impl MirroringAppState {
    fn hold(&self) {
        self.holds.borrow_mut().push(self.app.hold());
    }

    fn release(&self) {
        let _ = self.holds.borrow_mut().pop();
    }

    fn set_state(&self, name: &str, value: &glib::Variant) {
        if let Some(act) = self
            .app
            .lookup_action(name)
            .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
        {
            if act.state().as_ref() != Some(value) {
                act.set_state(value);
            }
        }
    }

    fn flex(&self) -> bool {
        self.app
            .lookup_action("flex")
            .and_then(|a| a.state())
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
    }

    fn facing(&self) -> String {
        self.app
            .lookup_action("camera-facing")
            .and_then(|a| a.state())
            .and_then(|v| v.get::<String>())
            .unwrap_or_else(|| "back".to_string())
    }

    fn session_running(sess: &Option<Rc<ScrcpySession>>) -> bool {
        sess.as_ref().is_some_and(|s| s.running())
    }

    fn current_serial(&self) -> Option<String> {
        if let Some(ref s) = *self.mirror.borrow() {
            if s.running() {
                return Some(s.device.serial.clone());
            }
        }
        if let Some(ref s) = *self.camera.borrow() {
            if s.running() {
                return Some(s.device.serial.clone());
            }
        }
        None
    }

    fn display_name(&self, device: &AdbDevice) -> String {
        self.names
            .borrow()
            .get(&device.serial)
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let m = device.model();
                if m.is_empty() {
                    "スマートフォン".into()
                } else {
                    m
                }
            })
    }

    fn devices_changed(self: &Rc<Self>) {
        let devs = self.tracker.devices.borrow().clone().unwrap_or_default();
        let cur = self.current_serial();
        let chosen = core::choose_device(&devs, cur.as_deref()).cloned();
        self.update_device_name(chosen.as_ref());
    }

    fn update_device_name(self: &Rc<Self>, device: Option<&AdbDevice>) {
        let Some(dev) = device else {
            *self.name_serial.borrow_mut() = None;
            self.set_state("device-name", &"".to_variant());
            return;
        };
        if self.name_serial.borrow().as_deref() == Some(&dev.serial) {
            return;
        }
        *self.name_serial.borrow_mut() = Some(dev.serial.clone());
        if let Some(cached) = self.names.borrow().get(&dev.serial).cloned() {
            self.set_state("device-name", &cached.to_variant());
            return;
        }
        let ser = dev.serial.clone();
        let model = dev.model();
        let this = self.clone();
        self.adb.device_name(&dev.serial, move |val| {
            let name = if val.is_empty() { model } else {
                this.names.borrow_mut().insert(ser.clone(), val.clone());
                val
            };
            if this.name_serial.borrow().as_deref() == Some(&ser) {
                this.set_state("device-name", &name.to_variant());
            }
        });
    }

    fn resolve_device(
        self: &Rc<Self>,
        selected_serial: Option<String>,
        cb: impl FnOnce(Option<AdbDevice>, Option<String>) + 'static,
    ) {
        if selected_serial.is_none() && self.prefs.borrow().tailscale_device.is_some() {
            self.resolve_tailscale(Box::new(cb));
            return;
        }
        let pref = self.current_serial();
        let this = self.clone();
        self.adb.devices(move |devices, res| {
            if let Some(ref sel) = selected_serial {
                if let Some(d) = devices.iter().find(|d| d.serial == *sel && d.ready()) {
                    cb(Some(d.clone()), None);
                } else {
                    cb(None, Some("指定された端末が見つかりません。".into()));
                }
                return;
            }
            if let Some(d) = core::choose_device(&devices, pref.as_deref()) {
                cb(Some(d.clone()), None);
                return;
            }
            if res.status < 0 && devices.is_empty() {
                cb(None, Some(format!("adb を実行できません: {}", res.stderr.trim())));
                return;
            }
            let prob = core::device_problem(&devices);
            let this2 = this.clone();
            this.adb.mdns_services(move |svcs, _| {
                let cands = core::connect_services(&svcs);
                this2.try_mdns_connect(cands, prob, Box::new(cb));
            });
        });
    }

    fn try_mdns_connect(
        self: &Rc<Self>,
        mut cands: Vec<core::MdnsService>,
        problem: Option<String>,
        cb: AutoCallback,
    ) {
        if cands.is_empty() {
            cb(None, problem);
            return;
        }
        let svc = cands.remove(0);
        log(&format!("無線でつないでみます: {} ({})", svc.instance, svc.address));
        let this = self.clone();
        self.adb.connect(&svc.address, move |res| {
            if !core::parse_connect_output(&res.output()) {
                this.try_mdns_connect(cands, problem, cb);
                return;
            }
            let this2 = this.clone();
            this.adb.devices(move |devs, _| {
                if let Some(d) = core::choose_device(&devs, None) {
                    cb(Some(d.clone()), None);
                } else {
                    this2.try_mdns_connect(cands, problem, cb);
                }
            });
        });
    }

    fn with_device(self: &Rc<Self>, cb: impl FnOnce(AdbDevice) + 'static) {
        if let Some(ref m) = *self.mirror.borrow() {
            if m.running() {
                cb(m.device.clone());
                return;
            }
        }
        if let Some(ref c) = *self.camera.borrow() {
            if c.running() {
                cb(c.device.clone());
                return;
            }
        }
        if let Some(devs) = self.tracker.devices.borrow().as_ref() {
            if let Some(d) = core::choose_device(devs, None) {
                cb(d.clone());
                return;
            }
        }
        self.hold();
        let this = self.clone();
        self.resolve_device(None, move |found, prob| {
            match found {
                Some(d) => cb(d),
                None => this.notify(
                    "device",
                    "スマートフォンが見つかりません",
                    prob.as_deref().unwrap_or("USB でつなぐか、ワイヤレス デバッグをオンにしてください。"),
                    None,
                ),
            }
            this.release();
        });
    }

    fn adb_shell(self: &Rc<Self>, dev: &AdbDevice, args: Vec<String>) {
        self.hold();
        let this = self.clone();
        let args_log = args.join(" ");
        self.adb.shell(&dev.serial, &args, move |r| {
            if !r.ok {
                log(&format!("adb shell {args_log} が失敗しました: {}", r.output()));
            }
            this.release();
        });
    }

    fn send_key(self: &Rc<Self>, keycode: &'static str) {
        let this = self.clone();
        self.with_device(move |dev| {
            let mut disp_id = None;
            if let Some(ref m) = *this.mirror.borrow() {
                if m.running() && m.device.serial == dev.serial {
                    disp_id = m.display_id.get();
                }
            }
            this.adb_shell(&dev, core::keyevent_args(keycode, disp_id));
        });
    }

    fn statusbar(self: &Rc<Self>, cmd: &'static str) {
        let this = self.clone();
        self.with_device(move |dev| {
            this.adb_shell(&dev, vec!["cmd".into(), "statusbar".into(), cmd.into()]);
        });
    }

    fn open_app(self: &Rc<Self>, package: &str) {
        if !core::valid_package_name(package) {
            log(&format!("open-app: パッケージ名として正しくないので無視します: {package:?}"));
            return;
        }
        let m_opt = self.mirror.borrow().clone();
        if !Self::session_running(&m_opt) {
            self.start_mirroring(Some(package.to_string()), None);
            return;
        }
        let session = m_opt.unwrap();
        if !session.flex.get() || session.display_id.get().is_some() {
            if let Ok(args) = core::open_app_args(package, session.display_id.get()) {
                self.adb_shell(&session.device, args);
            }
            return;
        }
        self.hold();
        let pkg = package.to_string();
        let done = Rc::new(Cell::new(false));
        let done1 = done.clone();
        let this1 = self.clone();
        let sess1 = session.clone();
        let pkg1 = pkg.clone();
        *session.callbacks.on_display_id.borrow_mut() = Some(Rc::new(move |did| {
            if done1.get() {
                return;
            }
            done1.set(true);
            if sess1.running() {
                if let Ok(args) = core::open_app_args(&pkg1, Some(did)) {
                    this1.adb_shell(&sess1.device, args);
                }
            }
            this1.release();
        }));
        let this2 = self.clone();
        let sess2 = session;
        glib::timeout_add_local_once(Duration::from_millis(8000), move || {
            if done.get() {
                return;
            }
            done.set(true);
            if sess2.running() {
                if let Ok(args) = core::open_app_args(&pkg, sess2.display_id.get()) {
                    this2.adb_shell(&sess2.device, args);
                }
            }
            this2.release();
        });
    }

    fn on_mirror(self: &Rc<Self>) {
        if Self::session_running(&self.mirror.borrow()) {
            if let Some(ref c) = *self.connecting.borrow() {
                c.present();
            }
            return;
        }
        if let Some(ref ob) = *self.onboarding.borrow() {
            *ob.intent.borrow_mut() = "mirror".into();
            ob.present();
            return;
        }
        self.start_mirroring(None, None);
    }

    fn start_mirroring(self: &Rc<Self>, start_app: Option<String>, selected_serial: Option<String>) {
        if let Some(sa) = start_app {
            *self.pending_start_app.borrow_mut() = Some(sa);
        }
        if Self::session_running(&self.mirror.borrow()) || self.pending_mirror.get() {
            return;
        }
        self.pending_mirror.set(true);
        self.hold();
        let this = self.clone();
        self.resolve_device(selected_serial, move |dev, prob| {
            this.pending_mirror.set(false);
            if prob.as_deref() != Some("cancelled") {
                match dev {
                    Some(d) => this.launch_mirror_unlocked(d),
                    None => this.show_onboarding("mirror", prob),
                }
            }
            this.release();
        });
    }

    fn launch_mirror_unlocked(self: &Rc<Self>, device: AdbDevice) {
        if !self.flex() {
            self.launch_mirror(device);
            return;
        }
        self.pending_mirror.set(true);
        self.hold();
        let this = self.clone();
        let dev = device.clone();
        self.adb.keyguard_showing(&device.serial, move |locked| {
            this.pending_mirror.set(false);
            if locked == Some(true) {
                this.apply_flex(false, false);
                this.explain_flex_locked(&dev);
            }
            this.launch_mirror(dev);
            this.release();
        });
    }

    fn apply_flex(self: &Rc<Self>, flex: bool, restart: bool) {
        if let Some(act) = self
            .app
            .lookup_action("flex")
            .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
        {
            if act.state().and_then(|v| v.get::<bool>()) == Some(flex) {
                return;
            }
            act.set_state(&flex.to_variant());
            {
                let mut p = self.prefs.borrow_mut();
                p.flex = flex;
                save_prefs(&p);
            }
            if restart && Self::session_running(&self.mirror.borrow()) {
                self.restart_session("mirror");
            }
        }
    }

    fn explain_flex_locked(&self, device: &AdbDevice) {
        let name = self.display_name(device);
        self.notify(
            "flex",
            "サイズ可変はロックを解除してから使えます",
            &format!(
                "{name} がロックされている間は、サイズ可変の画面に何も映りません。ミラーリングの画面でロックを解除してから、もう一度押してください。"
            ),
            None,
        );
    }

    fn launch_token(win: &adw::ApplicationWindow) -> Option<String> {
        let ctx = gtk::prelude::WidgetExt::display(win).app_launch_context();
        ctx.startup_notify_id(None::<&gio::AppInfo>, &[]).map(|g| g.to_string()).filter(|s| !s.is_empty())
    }

    fn launch_mirror(self: &Rc<Self>, device: AdbDevice) {
        let flex = self.flex();
        let start_app = self.pending_start_app.borrow_mut().take();
        let args = match core::mirror_args(
            &device.serial,
            flex,
            start_app.as_deref(),
            TURN_SCREEN_OFF,
            KEEP_ACTIVE,
            BORDERLESS,
            FREE_ASPECT,
            WINDOW_TITLE,
            KEYBOARD_MODE,
        ) {
            Ok(a) => a,
            Err(e) => {
                log(&format!("mirror args error: {e}"));
                return;
            }
        };
        let session = ScrcpySession::new("mirror", device.clone(), args, HashMap::new());
        session.flex.set(flex);
        {
            let this1 = self.clone();
            let s1 = session.clone();
            *session.callbacks.on_ready.borrow_mut() = Some(Rc::new(move || {
                let is_same = this1.mirror.borrow().as_ref().is_some_and(|m| Rc::ptr_eq(m, &s1));
                if is_same {
                    this1.close_connecting();
                }
            }));
            let this2 = self.clone();
            let s2 = session.clone();
            *session.callbacks.on_exited.borrow_mut() = Some(Rc::new(move |status, stopped| {
                this2.mirror_exited(&s2, status, stopped);
            }));
        }
        *self.mirror.borrow_mut() = Some(session.clone());
        self.hold();
        self.set_state("mirroring", &true.to_variant());
        self.update_device_name(Some(&device));

        let this_c = self.clone();
        let this_d = self.clone();
        let cw = ConnectingWindow::new(
            &self.app,
            &self.display_name(&device),
            flex,
            None,
            move || this_c.stop_mirroring(),
            move |win| {
                if let Some(ref c) = *this_d.connecting.borrow() {
                    if &c.window == win {
                        *this_d.connecting.borrow_mut() = None;
                    }
                }
            },
        );
        *self.connecting.borrow_mut() = Some(cw.clone());
        cw.present();

        let spawned = Rc::new(Cell::new(false));
        let timer_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let sig_id: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::new(RefCell::new(None));

        let spawn_fn: Rc<dyn Fn()> = {
            let spawned_c = spawned.clone();
            let timer_c = timer_id.clone();
            let sig_c = sig_id.clone();
            let cw_c = cw.clone();
            let sess_c = session.clone();
            let this_c = self.clone();
            Rc::new(move || {
                if spawned_c.get() {
                    return;
                }
                spawned_c.set(true);
                if let Some(sid) = sig_c.borrow_mut().take() {
                    cw_c.window.disconnect(sid);
                }
                if let Some(src) = timer_c.borrow_mut().take() {
                    src.remove();
                }
                let is_same = this_c
                    .mirror
                    .borrow()
                    .as_ref()
                    .is_some_and(|m| Rc::ptr_eq(m, &sess_c));
                if !is_same || sess_c.finished.get() {
                    return;
                }
                let tok = Self::launch_token(&cw_c.window);
                *sess_c.environment.borrow_mut() = core::scrcpy_environment(tok.as_deref());
                if let Err(e) = sess_c.start() {
                    sess_c.fail_to_start(e.message());
                }
            })
        };

        let sf1 = spawn_fn.clone();
        let hid = cw.window.connect_is_active_notify(move |w| {
            if w.is_active() {
                sf1();
            }
        });
        *sig_id.borrow_mut() = Some(hid);

        let sf2 = spawn_fn;
        let tid_c = timer_id.clone();
        let tsrc = glib::timeout_add_local_once(Duration::from_millis(FOCUS_WAIT_MS), move || {
            *tid_c.borrow_mut() = None;
            sf2();
        });
        *timer_id.borrow_mut() = Some(tsrc);

        let this_max = self.clone();
        let cw_max = cw;
        let sess_max = session;
        glib::timeout_add_local_once(Duration::from_millis(CONNECTING_MAX_MS), move || {
            let same_cw = this_max
                .connecting
                .borrow()
                .as_ref()
                .is_some_and(|c| Rc::ptr_eq(c, &cw_max));
            if same_cw && sess_max.running() {
                log("映像の 1 枚目を待たずに、接続中の表示を閉じます");
                this_max.close_connecting();
            }
        });
    }

    fn close_connecting(&self) {
        if let Some(cw) = self.connecting.borrow_mut().take() {
            cw.dismiss();
        }
    }

    fn mirror_exited(self: &Rc<Self>, session: &Rc<ScrcpySession>, status: i32, stopped: bool) {
        if self.mirror.borrow().as_ref().is_some_and(|m| Rc::ptr_eq(m, session)) {
            *self.mirror.borrow_mut() = None;
        }
        self.close_connecting();
        if self.restart_mirror.get() {
            self.restart_mirror.set(false);
            self.launch_mirror_unlocked(session.device.clone());
            self.release();
            return;
        }
        self.set_state("mirroring", &false.to_variant());
        let name = self.display_name(&session.device);
        let kind = core::classify_exit(status, stopped);
        if kind == "normal" && session.is_ready.get() && POWER_OFF_ON_CLOSE {
            self.adb_shell(&session.device, core::sleep_args());
        }
        if kind == "disconnected" {
            self.notify(
                "mirroring",
                "ミラーリングを終了しました",
                &format!("{name} との接続が切れました。"),
                None,
            );
        } else if kind == "failed" {
            let tail: Vec<String> = session.tail.borrow().iter().cloned().collect();
            let reason = core::failure_summary(&tail);
            let msg = if reason.is_empty() {
                format!("scrcpy が終了しました (終了コード {status})")
            } else {
                reason
            };
            self.notify("mirroring", "ミラーリングできませんでした", &msg, None);
        }
        self.release();
    }

    fn stop_mirroring(&self) {
        if self.pending_mirror.get() {
            self.cancel_auto_connect();
        }
        self.restart_mirror.set(false);
        if let Some(m) = self.mirror.borrow().clone() {
            if m.running() {
                m.stop();
            }
        }
    }

    // ---- Camera ----
    fn camera_sink(&self) -> Option<String> {
        let Some(sink) = core::find_v4l2_device(
            CAMERA_CARD_LABEL,
            std::path::Path::new("/sys/class/video4linux"),
            std::path::Path::new("/dev"),
        ) else {
            self.notify(
                "camera",
                "連係カメラを使えません",
                &format!("仮想カメラ「{CAMERA_CARD_LABEL}」が見つかりません。v4l2loopback が card_label=\"{CAMERA_CARD_LABEL}\" で読み込まれているか確認してください。"),
                None,
            );
            return None;
        };
        if !writable_check(&sink) {
            self.notify(
                "camera",
                "連係カメラを使えません",
                &format!("{sink} に書き込む権限がありません。video グループに入っているか確認してください。"),
                None,
            );
            return None;
        }
        Some(sink)
    }

    fn start_camera(self: &Rc<Self>, selected_serial: Option<String>) {
        if Self::session_running(&self.camera.borrow()) || self.pending_camera.get() {
            return;
        }
        if self.camera_sink().is_none() {
            self.set_state("camera", &false.to_variant());
            return;
        }
        self.pending_camera.set(true);
        self.hold();
        let this = self.clone();
        self.resolve_device(selected_serial, move |dev, prob| {
            this.pending_camera.set(false);
            if prob.as_deref() != Some("cancelled") {
                match dev {
                    Some(d) => this.launch_camera(d),
                    None => this.show_onboarding("camera", prob),
                }
            }
            this.release();
        });
    }

    fn launch_camera(self: &Rc<Self>, device: AdbDevice) {
        let Some(sink) = self.camera_sink() else {
            self.set_state("camera", &false.to_variant());
            return;
        };
        let facing = self.facing();
        let Ok(args) = core::camera_args(&device.serial, &facing, &sink) else {
            self.set_state("camera", &false.to_variant());
            return;
        };
        let session = ScrcpySession::new("camera", device.clone(), args, core::scrcpy_environment(None));
        *session.facing.borrow_mut() = facing;
        {
            let this1 = self.clone();
            let s1 = session.clone();
            *session.callbacks.on_ready.borrow_mut() = Some(Rc::new(move || {
                let same = this1.camera.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, &s1));
                if same {
                    let name = this1.display_name(&s1.device);
                    let f = facing_label(&s1.facing.borrow());
                    this1.notify(
                        "camera",
                        "連係カメラを使っています",
                        &format!("{name} の{f}カメラを「{CAMERA_CARD_LABEL}」として使えます。"),
                        Some(("停止", "app.stop-camera")),
                    );
                }
            }));
            let this2 = self.clone();
            let s2 = session.clone();
            *session.callbacks.on_exited.borrow_mut() = Some(Rc::new(move |status, stopped| {
                this2.camera_exited(&s2, status, stopped);
            }));
        }
        if let Err(e) = session.start() {
            self.notify("camera", "連係カメラを開始できませんでした", e.message(), None);
            self.set_state("camera", &false.to_variant());
            return;
        }
        *self.camera.borrow_mut() = Some(session);
        self.hold();
        self.set_state("camera", &true.to_variant());
        self.update_device_name(Some(&device));
    }

    fn camera_exited(self: &Rc<Self>, session: &Rc<ScrcpySession>, status: i32, stopped: bool) {
        if self.camera.borrow().as_ref().is_some_and(|c| Rc::ptr_eq(c, session)) {
            *self.camera.borrow_mut() = None;
        }
        if self.restart_camera.get() {
            self.restart_camera.set(false);
            self.launch_camera(session.device.clone());
            self.release();
            return;
        }
        self.set_state("camera", &false.to_variant());
        let kind = core::classify_exit(status, stopped);
        if kind == "normal" {
            self.app.withdraw_notification("camera");
        } else if kind == "disconnected" {
            self.notify(
                "camera",
                "連係カメラが止まりました",
                &format!("{} との接続が切れました。", self.display_name(&session.device)),
                None,
            );
        } else {
            let tail: Vec<String> = session.tail.borrow().iter().cloned().collect();
            let reason = core::failure_summary(&tail);
            let msg = if reason.is_empty() {
                format!("scrcpy が終了しました (終了コード {status})")
            } else {
                reason
            };
            self.notify("camera", "連係カメラを開始できませんでした", &msg, None);
        }
        self.release();
    }

    fn stop_camera(&self) {
        if self.pending_camera.get() {
            self.cancel_auto_connect();
        }
        self.restart_camera.set(false);
        if let Some(c) = self.camera.borrow().clone() {
            if c.running() {
                c.stop();
            }
        }
    }

    fn restart_session(&self, kind: &str) {
        if kind == "mirror" {
            if let Some(m) = self.mirror.borrow().clone() {
                if m.running() {
                    self.restart_mirror.set(true);
                    m.stop();
                }
            }
        } else if let Some(c) = self.camera.borrow().clone() {
            if c.running() {
                self.restart_camera.set(true);
                c.stop();
            }
        }
    }

    fn stop_all(&self) {
        self.cancel_auto_connect();
        self.stop_mirroring();
        self.stop_camera();
    }

    fn show_onboarding(self: &Rc<Self>, intent: &str, problem: Option<String>) {
        if self.onboarding.borrow().is_none() {
            let ep = self.prefs.borrow().last_endpoint.clone();
            let t_c = self.clone();
            let t_d = self.clone();
            let ob = OnboardingWindow::new(
                &self.app,
                self.adb.clone(),
                self.tracker.clone(),
                intent,
                problem.as_deref(),
                &ep,
                move |win, serial| {
                    log(&format!("つながりました: {serial}"));
                    win.succeeded.set(true);
                    let rep = win.remembered_endpoint.borrow().clone();
                    if !rep.is_empty() {
                        {
                            let mut p = t_c.prefs.borrow_mut();
                            if p.last_endpoint != rep {
                                p.last_endpoint = rep.clone();
                                save_prefs(&p);
                            }
                        }
                        t_c.remember_tailscale_device(serial);
                    }
                    let int = win.intent.borrow().clone();
                    if int == "camera" {
                        t_c.start_camera(Some(serial.to_string()));
                    } else {
                        t_c.start_mirroring(None, Some(serial.to_string()));
                    }
                    win.close();
                },
                move |win| {
                    if let Some(ref cur) = *t_d.onboarding.borrow() {
                        if Rc::ptr_eq(cur, win) {
                            *t_d.onboarding.borrow_mut() = None;
                        }
                    }
                    if !win.succeeded.get() {
                        *t_d.pending_start_app.borrow_mut() = None;
                    }
                },
            );
            *self.onboarding.borrow_mut() = Some(ob);
        } else if let Some(ref ob) = *self.onboarding.borrow() {
            *ob.intent.borrow_mut() = intent.to_string();
        }
        if let Some(ref ob) = *self.onboarding.borrow() {
            ob.present();
        }
    }

    fn notify(&self, key: &str, title: &str, body: &str, button: Option<(&str, &str)>) {
        let notif = gio::Notification::new(title);
        notif.set_body(Some(body));
        notif.set_icon(&gio::ThemedIcon::new(APP_ID));
        if let Some((lbl, act)) = button {
            notif.add_button(lbl, act);
        }
        self.app.send_notification(Some(key), &notif);
        log(&format!("通知: {title} — {body}"));
    }

    fn resolve_tailscale(self: &Rc<Self>, cb: AutoCallback) {
        if self.auto_stop.borrow().is_some() {
            self.auto_callbacks.borrow_mut().push(cb);
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        *self.auto_stop.borrow_mut() = Some(stop.clone());
        *self.auto_callbacks.borrow_mut() = vec![cb];

        let this_c = self.clone();
        let cw = ConnectingWindow::new(
            &self.app,
            "Tailscale のスマートフォン",
            false,
            Some("接続先を自動確認しています。ポートが変わっている場合は少し時間がかかります。"),
            move || this_c.cancel_auto_connect(),
            move |_| {},
        );
        *self.auto_window.borrow_mut() = Some(cw.clone());
        cw.present();

        let Some(prof) = self.prefs.borrow().tailscale_device.clone() else {
            return;
        };
        let done_cnt = Arc::new(AtomicUsize::new(0));
        let total_cnt = Arc::new(AtomicUsize::new(0));
        let dc = done_cnt.clone();
        let tc = total_cnt.clone();
        let stop_p = stop.clone();
        let this_p = self.clone();
        let progress_timer = glib::timeout_add_local(Duration::from_millis(250), move || {
            if stop_p.load(Ordering::Acquire) {
                return glib::ControlFlow::Break;
            }
            let t = tc.load(Ordering::Acquire);
            if t > 0 {
                let d = dc.load(Ordering::Acquire);
                let pct = (d * 100) / t;
                if let Some(ref w) = *this_p.auto_window.borrow() {
                    w.set_status(&format!("接続ポートを探しています… {pct}%"));
                }
            }
            glib::ControlFlow::Continue
        });

        let adb_exec = self.adb.executable.clone();
        let this = self.clone();
        let stop_chk = stop.clone();
        glib::spawn_future_local(async move {
            let res = gio::spawn_blocking(move || {
                let prog_cb = |d: usize, t: usize| {
                    done_cnt.store(d, Ordering::Release);
                    total_cnt.store(t, Ordering::Release);
                };
                autoconnect::reconnect(&adb_exec, &prof, &stop, Some(&prog_cb))
            })
            .await;

            progress_timer.remove();
            let same = this
                .auto_stop
                .borrow()
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &stop_chk));
            if !same {
                return;
            }
            if let Some(w) = this.auto_window.borrow_mut().take() {
                w.dismiss();
            }
            *this.auto_stop.borrow_mut() = None;
            let callbacks: Vec<AutoCallback> = this.auto_callbacks.borrow_mut().drain(..).collect();
            if stop_chk.load(Ordering::Acquire) {
                for cb in callbacks {
                    cb(None, Some("cancelled".into()));
                }
                return;
            }
            let (dev, upd_prof, err) = match res {
                Ok(triple) => triple,
                Err(_) => (None, None, Some("接続処理に失敗しました".into())),
            };
            if let (Some(_), Some(up)) = (&dev, &upd_prof) {
                let ep = core::format_endpoint(&up.host, up.port);
                let mut p = this.prefs.borrow_mut();
                p.tailscale_device = Some(up.clone());
                p.last_endpoint = ep.clone();
                save_prefs(&p);
                log(&format!("Tailscale 接続成功: {ep}"));
            }
            for cb in callbacks {
                cb(dev.clone(), err.clone());
            }
        });
    }

    fn cancel_auto_connect(&self) {
        if let Some(ref s) = *self.auto_stop.borrow() {
            s.store(true, Ordering::Release);
        }
        if let Some(w) = self.auto_window.borrow_mut().take() {
            w.dismiss();
        }
    }

    fn remember_tailscale_device(self: &Rc<Self>, serial: &str) {
        let gen = self.learn_generation.get() + 1;
        self.learn_generation.set(gen);
        self.hold();
        let adb_exec = self.adb.executable.clone();
        let ser = serial.to_string();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let prof = gio::spawn_blocking(move || autoconnect::learn_profile(&adb_exec, &ser))
                .await
                .ok()
                .flatten();
            if let Some(up) = prof {
                if this.learn_generation.get() == gen {
                    let ep = core::format_endpoint(&up.host, up.port);
                    let mut p = this.prefs.borrow_mut();
                    p.tailscale_device = Some(up);
                    p.last_endpoint = ep;
                    save_prefs(&p);
                }
            }
            this.release();
        });
    }
}

fn add_actions(st: &Rc<MirroringAppState>) {
    let app = &st.app;
    let add_simple = |name: &str, f: Box<dyn Fn()>| {
        let act = gio::SimpleAction::new(name, None);
        act.connect_activate(move |_, _| f());
        app.add_action(&act);
    };

    {
        let s = st.clone();
        add_simple("mirror", Box::new(move || s.on_mirror()));
    }
    {
        let s = st.clone();
        add_simple("stop-mirroring", Box::new(move || s.stop_mirroring()));
    }
    {
        let s = st.clone();
        add_simple("home", Box::new(move || s.send_key("KEYCODE_HOME")));
    }
    {
        let s = st.clone();
        add_simple("back", Box::new(move || s.send_key("KEYCODE_BACK")));
    }
    {
        let s = st.clone();
        add_simple("recents", Box::new(move || s.send_key("KEYCODE_APP_SWITCH")));
    }
    {
        let s = st.clone();
        add_simple("control-center", Box::new(move || s.statusbar("expand-settings")));
    }
    {
        let s = st.clone();
        add_simple("notifications", Box::new(move || s.statusbar("expand-notifications")));
    }
    {
        let s = st.clone();
        add_simple(
            "keyboard-settings",
            Box::new(move || {
                let s2 = s.clone();
                s.with_device(move |d| s2.adb_shell(&d, core::keyboard_settings_args()));
            }),
        );
    }
    {
        let s = st.clone();
        let oa = gio::SimpleAction::new("open-app", Some(glib::VariantTy::STRING));
        oa.connect_activate(move |_, param| {
            if let Some(pkg) = param.and_then(|v| v.get::<String>()) {
                s.open_app(&pkg);
            }
        });
        app.add_action(&oa);
    }
    {
        let s = st.clone();
        add_simple("start-camera", Box::new(move || s.start_camera(None)));
    }
    {
        let s = st.clone();
        add_simple("stop-camera", Box::new(move || s.stop_camera()));
    }
    {
        let s = st.clone();
        add_simple("stop", Box::new(move || s.stop_all()));
    }
    {
        let s = st.clone();
        add_simple("onboarding", Box::new(move || s.show_onboarding("mirror", None)));
    }

    // Stateful actions
    {
        let s = st.clone();
        let act = gio::SimpleAction::new_stateful("mirroring", None, &false.to_variant());
        act.connect_change_state(move |_, v| {
            let Some(v) = v else { return };
            if v.get::<bool>() == Some(true) {
                s.start_mirroring(None, None);
            } else {
                s.stop_mirroring();
            }
        });
        app.add_action(&act);
    }
    {
        let s = st.clone();
        let act = gio::SimpleAction::new_stateful("camera", None, &false.to_variant());
        act.connect_change_state(move |_, v| {
            let Some(v) = v else { return };
            if v.get::<bool>() == Some(true) {
                s.start_camera(None);
            } else {
                s.stop_camera();
            }
        });
        app.add_action(&act);
    }
    {
        let s = st.clone();
        let init_f = st.prefs.borrow().camera_facing.clone();
        let act = gio::SimpleAction::new_stateful(
            "camera-facing",
            Some(glib::VariantTy::STRING),
            &init_f.to_variant(),
        );
        act.connect_change_state(move |a, v| {
            let Some(v) = v else { return };
            let Some(facing) = v.get::<String>() else { return };
            if !CAMERA_FACINGS.contains(&facing.as_str()) {
                log(&format!("camera-facing に使えない値: {facing:?}"));
                return;
            }
            if a.state().and_then(|s| s.get::<String>()).as_deref() == Some(facing.as_str()) {
                return;
            }
            a.set_state(v);
            {
                let mut p = s.prefs.borrow_mut();
                p.camera_facing = facing;
                save_prefs(&p);
            }
            if MirroringAppState::session_running(&s.camera.borrow()) {
                s.restart_session("camera");
            }
        });
        app.add_action(&act);
    }
    {
        let s = st.clone();
        let init_fx = st.prefs.borrow().flex;
        let act = gio::SimpleAction::new_stateful("flex", None, &init_fx.to_variant());
        act.connect_change_state(move |a, v| {
            let Some(v) = v else { return };
            if a.state().as_ref() == Some(v) {
                return;
            }
            let want = v.get::<bool>().unwrap_or(false);
            let m_opt = s.mirror.borrow().clone();
            if !want || !MirroringAppState::session_running(&m_opt) {
                s.apply_flex(want, true);
                return;
            }
            let sess = m_opt.unwrap();
            s.hold();
            let s2 = s.clone();
            let sess2 = sess.clone();
            s.adb.keyguard_showing(&sess.device.serial, move |locked| {
                if locked == Some(true) {
                    s2.explain_flex_locked(&sess2.device);
                } else if s2.mirror.borrow().as_ref().is_some_and(|m| Rc::ptr_eq(m, &sess2)) {
                    s2.apply_flex(true, true);
                }
                s2.release();
            });
        });
        app.add_action(&act);
    }
    {
        let act = gio::SimpleAction::new_stateful("device-name", None, &"".to_variant());
        act.connect_change_state(|_, _| {});
        app.add_action(&act);
    }
}

fn main() -> glib::ExitCode {
    if std::env::args().any(|a| a == "--self-check") {
        if let Err(e) = gtk::init() {
            eprintln!("self-check: GTK init error: {e}");
            return glib::ExitCode::from(1);
        }
        if let Err(errs) = validate_css(STYLE_CSS) {
            eprintln!("self-check: CSS parse error: {errs:?}");
            return glib::ExitCode::from(1);
        }
        println!("self-check: OK");
        return glib::ExitCode::SUCCESS;
    }

    glib::set_prgname(Some("android-mirroring"));
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    app.set_inactivity_timeout(INACTIVITY_TIMEOUT_MS);

    for (long, arg, desc, arg_desc) in [
        ("camera", glib::OptionArg::None, "連係カメラを開始する", None),
        ("facing", glib::OptionArg::String, "連係カメラの向き (back または front)", Some("向き")),
        ("flex", glib::OptionArg::None, "サイズ可変でミラーリングを開始する", None),
        ("stop", glib::OptionArg::None, "ミラーリングと連係カメラをすべて止める", None),
        ("stop-mirroring", glib::OptionArg::None, "ミラーリングを止める", None),
        ("stop-camera", glib::OptionArg::None, "連係カメラを止める", None),
        ("open-app", glib::OptionArg::String, "アプリを開いてミラーリングする", Some("パッケージ名")),
        ("onboarding", glib::OptionArg::None, "つなぎ方の案内を開く", None),
    ] {
        app.add_main_option(long, glib::Char::from(0), glib::OptionFlags::NONE, arg, desc, arg_desc);
    }

    let prefs = load_prefs();
    let adb = Adb::new(None);
    let tracker = DeviceTracker::new(adb.clone());
    let state = Rc::new(MirroringAppState {
        app: app.clone(),
        holds: RefCell::new(Vec::new()),
        prefs: RefCell::new(prefs),
        adb,
        tracker,
        mirror: RefCell::new(None),
        camera: RefCell::new(None),
        onboarding: RefCell::new(None),
        connecting: RefCell::new(None),
        pending_mirror: Cell::new(false),
        pending_camera: Cell::new(false),
        pending_start_app: RefCell::new(None),
        restart_mirror: Cell::new(false),
        restart_camera: Cell::new(false),
        names: RefCell::new(HashMap::new()),
        name_serial: RefCell::new(None),
        auto_stop: RefCell::new(None),
        auto_window: RefCell::new(None),
        auto_callbacks: RefCell::new(Vec::new()),
        learn_generation: Cell::new(0),
    });

    add_actions(&state);

    {
        let st = state.clone();
        state.tracker.connect_changed(move || st.devices_changed());
    }

    {
        let st = state.clone();
        app.connect_startup(move |a| {
            let prov = gtk::CssProvider::new();
            prov.load_from_string(STYLE_CSS);
            if let Some(disp) = gtk::gdk::Display::default() {
                glass::bind_color_scheme(&disp, &prov);
                gtk::style_context_add_provider_for_display(
                    &disp,
                    &prov,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
            std::mem::forget(prov);

            for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                let s = st.clone();
                let a2 = a.clone();
                glib::unix_signal_add_local(sig, move || {
                    log("終了の合図を受けました。scrcpy を止めてから終わります");
                    a2.set_inactivity_timeout(0);
                    s.stop_all();
                    if let Some(ref ob) = *s.onboarding.borrow() {
                        ob.close();
                    }
                    if let Some(ref cw) = *s.connecting.borrow() {
                        cw.dismiss();
                    }
                    glib::ControlFlow::Continue
                });
            }
            st.tracker.start();
        });
    }

    {
        let st = state.clone();
        app.connect_shutdown(move |_| {
            st.cancel_auto_connect();
            st.tracker.stop();
            if let Some(ref m) = *st.mirror.borrow() {
                m.stop();
            }
            if let Some(ref c) = *st.camera.borrow() {
                c.stop();
            }
            st.holds.borrow_mut().clear();
        });
    }

    app.connect_activate(|a| a.activate_action("mirror", None));

    app.connect_command_line(move |a, cl| {
        let dict = cl.options_dict();
        if let Ok(Some(facing)) = dict.lookup::<String>("facing") {
            if !CAMERA_FACINGS.contains(&facing.as_str()) {
                eprintln!("--facing は back か front: {facing}");
                return 2;
            }
            a.change_action_state("camera-facing", &facing.to_variant());
        }
        let mut handled = dict.contains("facing");
        if dict.contains("stop") {
            a.activate_action("stop", None);
            return 0;
        }
        if dict.contains("stop-mirroring") {
            a.activate_action("stop-mirroring", None);
            handled = true;
        }
        if dict.contains("stop-camera") {
            a.activate_action("stop-camera", None);
            handled = true;
        }
        if dict.contains("camera") {
            a.activate_action("start-camera", None);
            handled = true;
        }
        if dict.contains("flex") {
            a.change_action_state("flex", &true.to_variant());
            a.activate_action("mirror", None);
            handled = true;
        }
        if let Ok(Some(pkg)) = dict.lookup::<String>("open-app") {
            if !core::valid_package_name(&pkg) {
                eprintln!("パッケージ名として正しくありません: {pkg}");
                return 2;
            }
            a.activate_action("open-app", Some(&pkg.to_variant()));
            handled = true;
        }
        if dict.contains("onboarding") {
            a.activate_action("onboarding", None);
            handled = true;
        }
        if !handled {
            a.activate();
        }
        0
    });

    let code = app.run();
    if code == glib::ExitCode::SUCCESS {
        glib::ExitCode::SUCCESS
    } else {
        glib::ExitCode::from(1)
    }
}
