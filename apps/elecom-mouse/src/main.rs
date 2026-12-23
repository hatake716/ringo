#[allow(dead_code)]
mod backend;
mod matugen;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;

use backend::{action_label, discover, Controller, DiscoverRecord, MouseState};

const APP_ID: &str = "io.github.hatake716.ElecomMouse";
const BUTTON_TITLES: [&str; 5] = [
    "左ボタン",
    "右ボタン",
    "ホイールクリック",
    "戻るボタン",
    "進むボタン",
];

struct MainWindow {
    window: adw::ApplicationWindow,
    spinner: gtk::Spinner,
    refresh_btn: gtk::Button,
    apply_btn: gtk::Button,
    status: gtk::Label,
    device_row: adw::ComboRow,
    info_row: adw::ActionRow,
    profile_row: adw::ComboRow,
    dpi_row: adw::ComboRow,
    button_rows: Vec<adw::ComboRow>,
    state: RefCell<Option<MouseState>>,
    devices: RefCell<Vec<DiscoverRecord>>,
    selected_device: RefCell<Option<String>>,
    row_keys: RefCell<Vec<Vec<String>>>,
    dpis: RefCell<Vec<u16>>,
    busy: Cell<bool>,
    populating: Cell<bool>,
    close_pending: Cell<bool>,
    failed: Rc<Cell<bool>>,
}

impl MainWindow {
    fn new(app: &adw::Application, failed: Rc<Cell<bool>>) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("ELECOM マウス設定")
            .default_width(720)
            .default_height(850)
            .build();

        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let spinner = gtk::Spinner::new();
        header.pack_start(&spinner);

        let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh_btn.set_tooltip_text(Some("機器と設定を再読み込み"));
        header.pack_end(&refresh_btn);

        let apply_btn = gtk::Button::with_label("適用");
        apply_btn.add_css_class("suggested-action");
        header.pack_end(&apply_btn);
        toolbar.add_top_bar(&header);

        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let clamp = adw::Clamp::builder().maximum_size(680).build();
        let bx = gtk::Box::new(gtk::Orientation::Vertical, 22);
        bx.set_margin_top(20);
        bx.set_margin_bottom(20);
        bx.set_margin_start(20);
        bx.set_margin_end(20);

        let status = gtk::Label::new(Some("接続機器を確認しています…"));
        status.set_xalign(0.0);
        status.set_wrap(true);
        bx.append(&status);

        let device_group = adw::PreferencesGroup::builder().title("接続機器").build();
        let device_row = adw::ComboRow::builder()
            .title("マウス")
            .model(&gtk::StringList::new(&["検出中…"]))
            .build();
        device_group.add(&device_row);
        let info_row = adw::ActionRow::builder()
            .title("IST PLUS")
            .subtitle("設定を読み込むと機器情報が表示されます")
            .build();
        device_group.add(&info_row);
        bx.append(&device_group);

        let profiles = adw::PreferencesGroup::builder()
            .title("プロファイル")
            .description("「適用」で保存し、このプロファイルに切り替えます。")
            .build();
        let profile_row = adw::ComboRow::builder()
            .title("編集するプロファイル")
            .model(&gtk::StringList::new(&["1", "2", "3"]))
            .build();
        profiles.add(&profile_row);
        let dpi_row = adw::ComboRow::builder()
            .title("ポインターの感度")
            .subtitle("DPI")
            .model(&gtk::StringList::new(&["—"]))
            .build();
        profiles.add(&dpi_row);
        bx.append(&profiles);

        let mappings = adw::PreferencesGroup::builder()
            .title("ボタン割り当て")
            .description("本体に保存され、アプリを終了しても有効です。")
            .build();
        let mut button_rows = Vec::new();
        for title in BUTTON_TITLES {
            let row = adw::ComboRow::builder()
                .title(title)
                .model(&gtk::StringList::new(&["—"]))
                .build();
            mappings.add(&row);
            button_rows.push(row);
        }
        bx.append(&mappings);

        let note = gtk::Label::new(Some(
            "左クリックを残す必要があります。変更前の設定は自動でバックアップします。",
        ));
        note.set_xalign(0.0);
        note.set_wrap(true);
        note.add_css_class("dim-label");
        bx.append(&note);

        clamp.set_child(Some(&bx));
        scroll.set_child(Some(&clamp));
        toolbar.set_content(Some(&scroll));
        window.set_content(Some(&toolbar));

        let mw = Rc::new(Self {
            window,
            spinner,
            refresh_btn,
            apply_btn,
            status,
            device_row,
            info_row,
            profile_row,
            dpi_row,
            button_rows,
            state: RefCell::new(None),
            devices: RefCell::new(Vec::new()),
            selected_device: RefCell::new(None),
            row_keys: RefCell::new(Vec::new()),
            dpis: RefCell::new(Vec::new()),
            busy: Cell::new(false),
            populating: Cell::new(false),
            close_pending: Cell::new(false),
            failed,
        });

        {
            let mw_c = Rc::clone(&mw);
            mw.window.connect_close_request(move |_| {
                if mw_c.busy.get() {
                    mw_c.close_pending.set(true);
                    mw_c.set_status("通信が終わり次第、ウィンドウを閉じます。", false);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        {
            let mw_c = Rc::clone(&mw);
            mw.refresh_btn.connect_clicked(move |_| mw_c.on_refresh());
        }
        {
            let mw_c = Rc::clone(&mw);
            mw.apply_btn.connect_clicked(move |_| mw_c.on_apply());
        }
        {
            let mw_c = Rc::clone(&mw);
            mw.device_row.connect_selected_notify(move |row| {
                if !mw_c.populating.get() && !mw_c.busy.get() {
                    let idx = row.selected() as usize;
                    if idx < mw_c.devices.borrow().len() {
                        mw_c.select_device(idx);
                    }
                }
            });
        }
        {
            let mw_c = Rc::clone(&mw);
            mw.profile_row.connect_selected_notify(move |row| {
                if !mw_c.populating.get() && !mw_c.busy.get() {
                    if let Some(ref path) = *mw_c.selected_device.borrow() {
                        mw_c.load_state(path.clone(), Some(row.selected() as u8 + 1));
                    }
                }
            });
        }
        {
            let mw_c = Rc::clone(&mw);
            mw.dpi_row.connect_selected_notify(move |_| {
                if !mw_c.populating.get() {
                    mw_c.update_sensitivity();
                }
            });
        }
        for row in &mw.button_rows {
            let mw_c = Rc::clone(&mw);
            row.connect_selected_notify(move |_| {
                if !mw_c.populating.get() {
                    mw_c.update_sensitivity();
                }
            });
        }

        mw.update_sensitivity();
        mw
    }

    fn set_status(&self, text: &str, error: bool) {
        self.status.set_text(text);
        if error {
            self.status.add_css_class("error");
        } else {
            self.status.remove_css_class("error");
        }
    }

    fn selection(&self) -> Option<(u8, u16, Vec<String>)> {
        let rkeys = self.row_keys.borrow();
        let dpis = self.dpis.borrow();
        if rkeys.len() != self.button_rows.len() || dpis.is_empty() {
            return None;
        }
        let mut keys = Vec::with_capacity(self.button_rows.len());
        for (row, list) in self.button_rows.iter().zip(rkeys.iter()) {
            let idx = row.selected() as usize;
            keys.push(list.get(idx)?.clone());
        }
        let dpi_idx = self.dpi_row.selected() as usize;
        let dpi = *dpis.get(dpi_idx)?;
        let prof = (self.profile_row.selected() + 1) as u8;
        Some((prof, dpi, keys))
    }

    fn update_sensitivity(&self) {
        let busy = self.busy.get();
        let st_guard = self.state.borrow();
        let ready = st_guard.is_some() && !busy;
        let writable = ready
            && st_guard
                .as_ref()
                .map(|s| s.write_supported)
                .unwrap_or(false);
        self.spinner.set_spinning(busy);
        self.refresh_btn.set_sensitive(!busy);
        self.device_row
            .set_sensitive(!busy && !self.devices.borrow().is_empty());
        self.profile_row.set_sensitive(ready);
        let single_dpi = st_guard
            .as_ref()
            .map(|s| s.dpi_list.len() == 1)
            .unwrap_or(false);
        self.dpi_row.set_sensitive(writable && single_dpi);
        for row in &self.button_rows {
            row.set_sensitive(writable);
        }
        let mut dirty = false;
        if writable {
            if let (Some(st), Some((prof, dpi, keys))) = (st_guard.as_ref(), self.selection()) {
                dirty = prof != st.active_profile || dpi != st.dpi || keys != st.buttons;
            }
        }
        self.apply_btn.set_sensitive(writable && dirty);
    }

    fn run_worker<R, F, C>(self: &Rc<Self>, work_fn: F, on_ok: C)
    where
        R: Send + 'static,
        F: FnOnce() -> Result<R, String> + Send + 'static,
        C: FnOnce(&Rc<Self>, R) + 'static,
    {
        if self.busy.get() {
            return;
        }
        self.busy.set(true);
        self.update_sensitivity();
        self.set_status("マウスと通信しています…", false);
        let mw = Rc::clone(self);
        glib::spawn_future_local(async move {
            let res = gio::spawn_blocking(work_fn)
                .await
                .unwrap_or_else(|_| Err("バックグラウンド処理が失敗しました".into()));
            mw.busy.set(false);
            match res {
                Ok(val) => on_ok(&mw, val),
                Err(err) => mw.on_error(&err),
            }
            mw.update_sensitivity();
            if mw.close_pending.get() && !mw.busy.get() {
                mw.window.close();
            }
        });
    }

    fn on_refresh(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        *self.state.borrow_mut() = None;
        self.run_worker(|| Ok(discover()), |mw, devs| mw.on_devices(devs));
    }

    fn on_devices(self: &Rc<Self>, devices: Vec<DiscoverRecord>) {
        let previous = self.selected_device.borrow().clone();
        *self.devices.borrow_mut() = devices.clone();
        *self.selected_device.borrow_mut() = None;
        self.populating.set(true);
        let labels: Vec<&str> = if devices.is_empty() {
            vec!["デバイスなし"]
        } else {
            devices.iter().map(|d| d.label.as_str()).collect()
        };
        self.device_row.set_model(Some(&gtk::StringList::new(&labels)));
        let index = previous
            .as_deref()
            .and_then(|prev| devices.iter().position(|d| d.path == prev))
            .unwrap_or(0);
        self.device_row.set_selected(index as u32);
        self.populating.set(false);
        if devices.is_empty() {
            self.on_error("対応する IST PLUS が見つかりません。Bridge E とマウスの接続を確認してください。");
        } else {
            self.select_device(index);
        }
    }

    fn select_device(self: &Rc<Self>, index: usize) {
        *self.state.borrow_mut() = None;
        let device = {
            let devs = self.devices.borrow();
            devs.get(index).cloned()
        };
        let Some(dev) = device else {
            return;
        };
        if let Some(err) = dev.error {
            *self.selected_device.borrow_mut() = None;
            self.on_error(&err);
            return;
        }
        *self.selected_device.borrow_mut() = Some(dev.path.clone());
        self.load_state(dev.path, None);
    }

    fn load_state(self: &Rc<Self>, path: String, profile: Option<u8>) {
        *self.state.borrow_mut() = None;
        self.run_worker(
            move || {
                let mut ctrl = Controller::open_path(&path).map_err(|e| e.to_string())?;
                ctrl.read_state(profile).map_err(|e| e.to_string())
            },
            |mw, state| mw.on_state(state),
        );
    }

    fn on_state(&self, state: MouseState) {
        self.populating.set(true);
        let write_supported = state.write_supported;
        self.profile_row.set_selected((state.profile - 1) as u32);
        self.info_row.set_subtitle(&format!(
            "電池 {}%  ·  ファームウェア {}  ·  使用中: プロファイル {}",
            state.battery, state.firmware, state.active_profile
        ));
        let mut dpi_set: BTreeSet<u16> = state.available_dpi.iter().copied().collect();
        dpi_set.insert(state.dpi);
        let dpis: Vec<u16> = dpi_set.into_iter().collect();
        let dpi_labels: Vec<String> = dpis.iter().map(|n| format!("{n} DPI")).collect();
        let dpi_refs: Vec<&str> = dpi_labels.iter().map(String::as_str).collect();
        self.dpi_row.set_model(Some(&gtk::StringList::new(&dpi_refs)));
        if let Some(pos) = dpis.iter().position(|&d| d == state.dpi) {
            self.dpi_row.set_selected(pos as u32);
        }
        self.dpi_row.set_subtitle(if state.dpi_list.len() == 1 {
            "DPI"
        } else {
            "複数 DPI の設定を保持しています"
        });
        *self.dpis.borrow_mut() = dpis;

        let mut rkeys = Vec::with_capacity(self.button_rows.len());
        for (row, current) in self.button_rows.iter().zip(state.buttons.iter()) {
            let mut keys = state.available_actions.clone();
            if !keys.contains(current) {
                keys.push(current.clone());
            }
            let labels: Vec<&str> = keys
                .iter()
                .map(|k| action_label(k).unwrap_or("未対応の割り当て（維持）"))
                .collect();
            row.set_model(Some(&gtk::StringList::new(&labels)));
            if let Some(pos) = keys.iter().position(|k| k == current) {
                row.set_selected(pos as u32);
            }
            rkeys.push(keys);
        }
        *self.row_keys.borrow_mut() = rkeys;
        *self.state.borrow_mut() = Some(state);
        self.set_status(
            if write_supported {
                "設定を読み込みました。"
            } else {
                "このファームウェアは読み込みのみ対応しています。"
            },
            false,
        );
        self.populating.set(false);
        self.update_sensitivity();
    }

    fn on_error(&self, error: &str) {
        *self.state.borrow_mut() = None;
        self.failed.set(true);
        self.set_status(error, true);
        self.update_sensitivity();
    }

    fn on_apply(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let Some(old) = self.state.borrow().clone() else {
            return;
        };
        let Some(path) = self.selected_device.borrow().clone() else {
            return;
        };
        let Some((profile, dpi, keys)) = self.selection() else {
            return;
        };
        self.run_worker(
            move || {
                let mut ctrl = Controller::open_path(&path).map_err(|e| e.to_string())?;
                ctrl.apply(profile, dpi, &keys, Some(&old))
                    .map_err(|e| e.to_string())
            },
            |mw, state| {
                mw.on_state(state);
                mw.set_status("保存しました。選択したプロファイルが有効です。", false);
            },
        );
    }
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("使い方: elecom-mouse [--smoke-test]");
        return glib::ExitCode::SUCCESS;
    }
    let smoke = args.iter().any(|a| a == "--smoke-test");
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("GUI は通常ユーザーで起動してください。");
        return glib::ExitCode::from(1);
    }

    let flags = if smoke {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::FLAGS_NONE
    };
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();

    let failed = Rc::new(Cell::new(false));
    let win_cell: Rc<RefCell<Option<Rc<MainWindow>>>> = Rc::new(RefCell::new(None));
    let started = Instant::now();

    let failed_act = Rc::clone(&failed);
    let win_act = Rc::clone(&win_cell);
    app.connect_activate(move |application| {
        if let Some(display) = gtk::gdk::Display::default() {
            matugen::ensure_matugen_live_reload(&display);
        }
        if let Some(ref mw) = *win_act.borrow() {
            mw.window.present();
            return;
        }
        let mw = MainWindow::new(application, Rc::clone(&failed_act));
        mw.on_refresh();
        if smoke {
            let mw_c = Rc::clone(&mw);
            let app_c = application.clone();
            let failed_c = Rc::clone(&failed_act);
            glib::timeout_add_local(Duration::from_millis(250), move || {
                if !mw_c.busy.get() {
                    if mw_c.state.borrow().is_none() {
                        failed_c.set(true);
                    }
                    app_c.quit();
                    return glib::ControlFlow::Break;
                }
                if started.elapsed() > Duration::from_secs(60) {
                    failed_c.set(true);
                    mw_c.close_pending.set(true);
                }
                glib::ControlFlow::Continue
            });
        }
        mw.window.present();
        *win_act.borrow_mut() = Some(mw);
    });

    let code = app.run_with_args(&["elecom-mouse"]);
    if smoke && failed.get() {
        glib::ExitCode::from(1)
    } else {
        code
    }
}
