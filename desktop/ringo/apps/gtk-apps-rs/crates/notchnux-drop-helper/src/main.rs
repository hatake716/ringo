//! NotchNux Wayland DnD ヘルパー (`notchnux_drop_helper.py` の Rust/GTK4 置換)。
//!
//! 1 つの透明ウィンドウで次の 2 モードを切り替える:
//!   - drop zone: GNOME Shell 拡張がノッチ領域へ重ね、外部からのファイルドロップを `StageFiles` へ渡す
//!   - drag-out card: `notchnux://card` で渡されたファイルを `GtkDragSource` としてドラッグアウト可能にし、
//!     クリック・スクロールを GNOME Shell (`ForwardClick` / `ForwardScroll`) へ転送する。

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};
use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

const APP_ID: &str = "org.ringo.NotchHelper";
const EXT_BUS_NAME: &str = "org.gnome.Shell";
const EXT_PATH: &str = "/org/gnome/Shell/Extensions/NotchNux";
const EXT_IFACE: &str = "org.gnome.Shell.Extensions.NotchNux";

const CALL_TIMEOUT_MS: i32 = 5000;
const HIDE_IDLE_MS: u64 = 4000;

const CSS_DATA: &str = r#"
.notch-drag-window {
    background-color: transparent;
}
.notch-drag-icon-box {
    background-color: rgba(28, 28, 32, 0.96);
    border: 1px solid rgba(255, 255, 255, 0.25);
    border-radius: 14px;
    padding: 8px 16px;
    box-shadow: 0 6px 20px rgba(0, 0, 0, 0.6);
}
.notch-drag-icon-box label {
    font-size: 13px;
    font-weight: 600;
    color: #ffffff;
}
"#;

fn tr_default_label() -> &'static str {
    if is_japanese_locale() {
        "ここにファイルをドロップしてシェルフに追加"
    } else {
        "Drop files here to add them to the Shelf"
    }
}

fn tr_release_label() -> &'static str {
    if is_japanese_locale() {
        "ドロップしてシェルフに追加"
    } else {
        "Release to stage the files"
    }
}

fn tr_files_count(count: usize) -> String {
    if is_japanese_locale() {
        if count == 1 {
            "ファイル 1 件".to_string()
        } else {
            format!("ファイル {count} 件")
        }
    } else if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

fn is_japanese_locale() -> bool {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            if !val.is_empty() {
                return val.starts_with("ja");
            }
        }
    }
    false
}

fn files_from_uri_lines(text: &str) -> Vec<gio::File> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("file://") {
            out.push(gio::File::for_uri(trimmed));
        } else if trimmed.starts_with('/') {
            out.push(gio::File::for_path(trimmed));
        }
    }
    out
}

fn files_from_drop_value(value: &glib::Value) -> Vec<gio::File> {
    if let Ok(fl) = value.get::<gdk::FileList>() {
        return fl.files();
    }
    if let Ok(file) = value.get::<gio::File>() {
        return vec![file];
    }
    if let Ok(text) = value.get::<String>() {
        return files_from_uri_lines(&text);
    }
    Vec::new()
}

fn parse_wh_query(uri: &str) -> (i32, i32) {
    let Some((_, query)) = uri.split_once('?') else {
        return (0, 0);
    };
    let mut w = 0;
    let mut h = 0;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "w" => w = v.parse::<i32>().unwrap_or(0),
                "h" => h = v.parse::<i32>().unwrap_or(0),
                _ => {}
            }
        }
    }
    (w, h)
}

struct AppState {
    cold_hidden: Cell<bool>,
    invisible: bool,
    win: RefCell<Option<gtk::ApplicationWindow>>,
    zone_box: RefCell<Option<gtk::Box>>,
    label: RefCell<Option<gtk::Label>>,
    drag_source: RefCell<Option<gtk::DragSource>>,
    drag_files: RefCell<Vec<gio::File>>,
    drag_active: Cell<bool>,
    hide_source: RefCell<Option<glib::SourceId>>,
    bus: RefCell<Option<gio::DBusConnection>>,
}

impl AppState {
    fn new(cold_hidden: bool, invisible: bool) -> Rc<Self> {
        Rc::new(Self {
            cold_hidden: Cell::new(cold_hidden),
            invisible,
            win: RefCell::new(None),
            zone_box: RefCell::new(None),
            label: RefCell::new(None),
            drag_source: RefCell::new(None),
            drag_files: RefCell::new(Vec::new()),
            drag_active: Cell::new(false),
            hide_source: RefCell::new(None),
            bus: RefCell::new(None),
        })
    }

    fn session_bus(&self) -> Option<gio::DBusConnection> {
        if let Some(conn) = self.bus.borrow().clone() {
            return Some(conn);
        }
        match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
            Ok(conn) => {
                *self.bus.borrow_mut() = Some(conn.clone());
                Some(conn)
            }
            Err(_) => None,
        }
    }

    fn stage_uris(&self, uris: &[String]) -> bool {
        if uris.is_empty() {
            return false;
        }
        let Some(conn) = self.session_bus() else {
            return false;
        };
        let params = (uris,).to_variant();
        match conn.call_sync(
            Some(EXT_BUS_NAME),
            EXT_PATH,
            EXT_IFACE,
            "StageFiles",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT_MS,
            gio::Cancellable::NONE,
        ) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("[NotchNux-Helper] StageFiles failed: {e}");
                false
            }
        }
    }

    fn notify_click(&self, x: f64, y: f64, button: u32) {
        let Some(conn) = self.session_bus() else {
            return;
        };
        let params = (x as i32, y as i32, button as f64).to_variant();
        conn.call(
            Some(EXT_BUS_NAME),
            EXT_PATH,
            EXT_IFACE,
            "ForwardClick",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    fn notify_scroll(&self, dx: f64, dy: f64) {
        let Some(conn) = self.session_bus() else {
            return;
        };
        let params = (dx, dy).to_variant();
        conn.call(
            Some(EXT_BUS_NAME),
            EXT_PATH,
            EXT_IFACE,
            "ForwardScroll",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    fn notify_companion_drag(&self, active: bool) {
        let Some(conn) = self.session_bus() else {
            return;
        };
        let params = (active,).to_variant();
        if let Err(e) = conn.call_sync(
            Some(EXT_BUS_NAME),
            EXT_PATH,
            EXT_IFACE,
            "CompanionDragState",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        ) {
            eprintln!("[NotchNux-Helper] drag state notify failed: {e}");
        }
    }

    fn notify_zone_closed(&self) {
        let Some(conn) = self.session_bus() else {
            return;
        };
        conn.call(
            Some(EXT_BUS_NAME),
            EXT_PATH,
            EXT_IFACE,
            "DropZoneClosed",
            None,
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    fn cancel_hide(&self) {
        if let Some(id) = self.hide_source.borrow_mut().take() {
            id.remove();
        }
    }

    fn arm_hide(self: &Rc<Self>, ms: u64) {
        self.cancel_hide();
        let st = Rc::clone(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            *st.hide_source.borrow_mut() = None;
            let should_hide = st.win.borrow().as_ref().is_some_and(|w| w.is_visible())
                && st.drag_files.borrow().is_empty();
            if should_hide {
                if let Some(w) = st.win.borrow().as_ref() {
                    w.set_visible(false);
                }
                st.notify_zone_closed();
                eprintln!("[NotchNux-Helper] drop zone hidden by timeout");
            }
        });
        *self.hide_source.borrow_mut() = Some(id);
    }

    fn ensure_window(self: &Rc<Self>, app: &gtk::Application) {
        if self.win.borrow().is_some() {
            return;
        }

        let provider = gtk::CssProvider::new();
        provider.load_from_string(CSS_DATA);
        if let Some(disp) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &disp,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        let win = gtk::ApplicationWindow::builder()
            .application(app)
            .title("NotchNux")
            .default_width(600)
            .default_height(300)
            .decorated(false)
            .resizable(true)
            .focusable(false)
            .build();
        win.set_size_request(50, 50);
        win.add_css_class("notch-drag-window");
        win.set_opacity(if self.invisible { 0.01 } else { 0.01 });

        let zone_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .hexpand(true)
            .vexpand(true)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Fill)
            .build();

        let label = gtk::Label::builder()
            .label(tr_default_label())
            .wrap(true)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .vexpand(true)
            .build();
        zone_box.append(&label);

        let drop_target = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
        drop_target.set_types(&[
            gdk::FileList::static_type(),
            gio::File::static_type(),
            String::static_type(),
        ]);

        {
            let st = Rc::clone(self);
            drop_target.connect_enter(move |_, x, y| {
                eprintln!("[NotchNux-Helper] ZONE-ENTER x={x:.0} y={y:.0}");
                if let Some(lbl) = st.label.borrow().as_ref() {
                    lbl.set_text(tr_release_label());
                }
                st.arm_hide(HIDE_IDLE_MS);
                gdk::DragAction::COPY
            });
        }
        {
            let st = Rc::clone(self);
            drop_target.connect_motion(move |_, _, _| {
                st.arm_hide(HIDE_IDLE_MS);
                gdk::DragAction::COPY
            });
        }
        {
            let st = Rc::clone(self);
            drop_target.connect_leave(move |_| {
                if let Some(lbl) = st.label.borrow().as_ref() {
                    lbl.set_text(tr_default_label());
                }
                st.arm_hide(1000);
            });
        }
        {
            let st = Rc::clone(self);
            drop_target.connect_drop(move |_, value, _, _| {
                let files = files_from_drop_value(value);
                let uris: Vec<String> = files.iter().map(|f| f.uri().to_string()).collect();
                eprintln!("[NotchNux-Helper] drop: {} file(s)", uris.len());
                st.cancel_hide();
                if let Some(w) = st.win.borrow().as_ref() {
                    w.set_visible(false);
                }
                st.notify_zone_closed();
                if uris.is_empty() {
                    return true;
                }
                if st.stage_uris(&uris) {
                    eprintln!("[NotchNux-Helper] staged {} file(s)", uris.len());
                }
                true
            });
        }
        win.add_controller(drop_target);

        let drag_source = gtk::DragSource::builder()
            .actions(gdk::DragAction::COPY | gdk::DragAction::MOVE)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        {
            let st = Rc::clone(self);
            drag_source.connect_drag_begin(move |_, drag| {
                let files = st.drag_files.borrow().clone();
                if files.is_empty() {
                    return;
                }
                st.drag_active.set(true);
                let icon = gtk::DragIcon::for_drag(drag);
                let child = make_drag_icon(&files);
                icon.set_child(Some(&child));
                st.notify_companion_drag(true);
                eprintln!("[NotchNux-Helper] companion drag begin");
            });
        }
        {
            let st = Rc::clone(self);
            drag_source.connect_drag_end(move |_, _, _| {
                let st2 = Rc::clone(&st);
                glib::timeout_add_local_once(Duration::from_millis(100), move || {
                    st2.drag_active.set(false);
                });
                st.notify_companion_drag(false);
                eprintln!("[NotchNux-Helper] companion drag end");
            });
        }
        {
            let st = Rc::clone(self);
            drag_source.connect_drag_cancel(move |_, _, _| {
                let st2 = Rc::clone(&st);
                glib::timeout_add_local_once(Duration::from_millis(100), move || {
                    st2.drag_active.set(false);
                });
                st.notify_companion_drag(false);
                false
            });
        }
        win.add_controller(drag_source.clone());

        let click = gtk::GestureClick::builder()
            .button(0)
            .propagation_phase(gtk::PropagationPhase::Bubble)
            .build();
        {
            let st = Rc::clone(self);
            click.connect_released(move |gesture, _, x, y| {
                if st.drag_active.get() {
                    return;
                }
                let btn = gesture.current_button();
                st.notify_click(x, y, btn);
            });
        }
        win.add_controller(click);

        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL
                | gtk::EventControllerScrollFlags::DISCRETE,
        );
        {
            let st = Rc::clone(self);
            scroll.connect_scroll(move |_, dx, dy| {
                st.notify_scroll(dx, dy);
                glib::Propagation::Proceed
            });
        }
        win.add_controller(scroll);

        win.set_child(Some(&zone_box));
        *self.win.borrow_mut() = Some(win);
        *self.zone_box.borrow_mut() = Some(zone_box);
        *self.label.borrow_mut() = Some(label);
        *self.drag_source.borrow_mut() = Some(drag_source);
    }

    fn show_zone(self: &Rc<Self>, present: bool, w: i32, h: i32) {
        let win_opt = self.win.borrow().clone();
        let Some(win) = win_opt else {
            return;
        };
        win.set_opacity(0.01);
        if let Some(lbl) = self.label.borrow().as_ref() {
            lbl.set_visible(true);
            lbl.set_text(tr_default_label());
        }
        if w > 50 && h > 50 {
            win.set_size_request(w, h);
            win.set_default_size(w, h);
            if let Some(zb) = self.zone_box.borrow().as_ref() {
                zb.set_size_request(w, h);
            }
        }
        if !present {
            return;
        }
        let was_visible = win.is_visible();
        win.present();
        self.arm_hide(HIDE_IDLE_MS);
        if !was_visible {
            eprintln!("[NotchNux-Helper] drop zone shown ({w}x{h})");
        }
    }

    fn show_card(self: &Rc<Self>, files: Vec<gio::File>, w: i32, h: i32) {
        let len = files.len();
        *self.drag_files.borrow_mut() = files.clone();
        let win_opt = self.win.borrow().clone();
        let Some(win) = win_opt else {
            return;
        };
        win.set_opacity(0.01);
        if let Some(lbl) = self.label.borrow().as_ref() {
            lbl.set_visible(false);
        }
        if w > 50 && h > 20 {
            win.set_size_request(w, h);
            win.set_default_size(w, h);
            if let Some(zb) = self.zone_box.borrow().as_ref() {
                zb.set_size_request(w, h);
            }
        }
        let provider = make_file_provider(&files);
        if let Some(ds) = self.drag_source.borrow().as_ref() {
            ds.set_content(provider.as_ref());
        }
        self.cancel_hide();
        win.present();
        eprintln!("[NotchNux-Helper] drag-out active for {len} file(s), size={w}x{h}");
    }
}

fn make_drag_icon(files: &[gio::File]) -> gtk::Box {
    let bx = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    bx.add_css_class("notch-drag-icon-box");
    bx.append(&gtk::Image::from_icon_name("document-send-symbolic"));
    if files.len() == 1 {
        let name = files[0]
            .basename()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tr_files_count(1));
        let lbl = gtk::Label::builder()
            .label(name)
            .max_width_chars(28)
            .ellipsize(pango::EllipsizeMode::Middle)
            .build();
        bx.append(&lbl);
    } else {
        bx.append(&gtk::Label::new(Some(&tr_files_count(files.len()))));
    }
    bx
}

fn make_file_provider(files: &[gio::File]) -> Option<gdk::ContentProvider> {
    if files.is_empty() {
        return None;
    }
    let mut providers: Vec<gdk::ContentProvider> = Vec::new();
    let fl = gdk::FileList::from_array(files);
    providers.push(gdk::ContentProvider::for_value(&fl.to_value()));

    let mut uri_lines = String::new();
    for f in files {
        uri_lines.push_str(f.uri().as_str());
        uri_lines.push_str("\r\n");
    }
    let bytes = glib::Bytes::from_owned(uri_lines.into_bytes());
    providers.push(gdk::ContentProvider::for_bytes("text/uri-list", &bytes));

    if providers.len() > 1 {
        Some(gdk::ContentProvider::new_union(&providers))
    } else {
        providers.into_iter().next()
    }
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let mut warm_start = false;
    let mut invisible = false;
    let mut pass_args: Vec<String> = Vec::new();
    if let Some(first) = raw_args.first() {
        pass_args.push(first.clone());
    }
    for arg in raw_args.iter().skip(1) {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("notchnux-drop-helper 0.1.0");
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("usage: notchnux-drop-helper [--hidden] [--invisible] [URI...]");
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                if let Err(e) = gtk::init() {
                    eprintln!("self-check: GTK init failed: {e}");
                    return ExitCode::from(1);
                }
                return ExitCode::SUCCESS;
            }
            "--hidden" => warm_start = true,
            "--invisible" => invisible = true,
            _ => pass_args.push(arg.clone()),
        }
    }

    let state = AppState::new(warm_start, invisible);
    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    {
        let st = Rc::clone(&state);
        app.connect_activate(move |app| {
            st.ensure_window(app);
            if st.cold_hidden.get() {
                st.cold_hidden.set(false);
                return;
            }
            st.show_zone(true, 0, 0);
        });
    }

    {
        let st = Rc::clone(&state);
        app.connect_open(move |app, files, _| {
            st.ensure_window(app);
            if st.cold_hidden.get() {
                st.cold_hidden.set(false);
            }
            let mut cmd: Option<String> = None;
            let mut w = 0;
            let mut h = 0;
            let mut real = Vec::new();

            for f in files {
                let uri = f.uri().to_string();
                if uri.starts_with("notchnux:") {
                    let (qw, qh) = parse_wh_query(&uri);
                    if qw != 0 || qh != 0 {
                        w = qw;
                        h = qh;
                    }
                    cmd = Some(uri);
                } else {
                    real.push(f.clone());
                }
            }

            if let Some(ref c) = cmd {
                if c.contains("hide") {
                    st.cancel_hide();
                    st.drag_files.borrow_mut().clear();
                    if let Some(win) = st.win.borrow().as_ref() {
                        if win.is_visible() {
                            win.set_visible(false);
                            eprintln!("[NotchNux-Helper] drag card hidden");
                        }
                    }
                    return;
                }
                if c.contains("zone") {
                    st.show_zone(true, w, h);
                    return;
                }
            }
            st.show_card(real, w, h);
        });
    }

    let code = app.run_with_args(&pass_args);
    ExitCode::from(u8::try_from(code.value()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notchnux_uri_dimensions_and_file_lines() {
        assert_eq!(parse_wh_query("notchnux://zone?w=600&h=300"), (600, 300));
        assert_eq!(parse_wh_query("notchnux://hide"), (0, 0));
        let files = files_from_uri_lines("# comment\nfile:///tmp/a.txt\n/tmp/b.png\n");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].uri(), "file:///tmp/a.txt");
    }
}
