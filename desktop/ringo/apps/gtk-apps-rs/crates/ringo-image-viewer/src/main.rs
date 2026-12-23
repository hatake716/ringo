//! Ringo Image Viewer (`org.ringo.ImageViewer`) — GTK4 / libadwaita viewer with Liquid Glass.

mod gallery;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;
use gtk::gdk::prelude::GdkCairoContextExt;

use crate::gallery::{fit_scale, format_bytes, rotated_dimensions, scan_siblings};

const APP_ID: &str = "org.ringo.ImageViewer";
const STYLE_CSS: &str = include_str!("style.css");
const GLASS_SELECTORS: &[&str] = &[".ringo-img-header", ".ringo-img-hud"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (38, 41, 49);

struct ViewerState {
    window: adw::ApplicationWindow,
    title_widget: adw::WindowTitle,
    canvas: gtk::DrawingArea,
    zoom_label: gtk::Label,
    info_label: gtk::Label,
    empty_stack: gtk::Stack,
    files: RefCell<Vec<PathBuf>>,
    index: Cell<usize>,
    pixbuf: RefCell<Option<gdk_pixbuf::Pixbuf>>,
    anim_iter: RefCell<Option<gdk_pixbuf::PixbufAnimationIter>>,
    anim_source: RefCell<Option<glib::SourceId>>,
    fit_mode: Cell<bool>,
    zoom: Cell<f64>,
    rotation: Cell<u8>,
    flip_h: Cell<bool>,
    flip_v: Cell<bool>,
    pan_x: Cell<f64>,
    pan_y: Cell<f64>,
    drag_start: Cell<(f64, f64)>,
}

impl ViewerState {
    fn stop_anim(&self) {
        if let Some(src) = self.anim_source.borrow_mut().take() {
            src.remove();
        }
        *self.anim_iter.borrow_mut() = None;
    }

    fn current_path(&self) -> Option<PathBuf> {
        self.files.borrow().get(self.index.get()).cloned()
    }

    fn current_scale(&self) -> f64 {
        let Some(ref pb) = *self.pixbuf.borrow() else {
            return 1.0;
        };
        if self.fit_mode.get() {
            let (rw, rh) =
                rotated_dimensions(pb.width() as f64, pb.height() as f64, self.rotation.get());
            fit_scale(
                rw,
                rh,
                self.canvas.width().max(1) as f64,
                self.canvas.height().max(1) as f64,
            )
        } else {
            self.zoom.get()
        }
    }

    fn update_labels(&self) {
        let scale = self.current_scale();
        self.zoom_label.set_label(&format!("{}%", (scale * 100.0).round() as i32));
        if let Some(path) = self.current_path() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let count = self.files.borrow().len();
            let idx = self.index.get() + 1;
            self.title_widget.set_title(&name);
            let dim_str = self
                .pixbuf
                .borrow()
                .as_ref()
                .map(|p| format!("{} × {}", p.width(), p.height()))
                .unwrap_or_default();
            self.title_widget
                .set_subtitle(&format!("{idx} / {count}  ·  {dim_str}"));
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("-")
                .to_ascii_uppercase();
            self.info_label.set_label(&format!(
                "ファイル: {name}\n形式: {ext}\n解像度: {dim_str}\nサイズ: {}\n場所: {}",
                format_bytes(size),
                path.display()
            ));
        } else {
            self.title_widget.set_title("画像ビューアー");
            self.title_widget.set_subtitle("");
            self.info_label.set_label("画像が開かれていません");
        }
    }

    fn schedule_anim(self: &Rc<Self>) {
        let delay = self
            .anim_iter
            .borrow()
            .as_ref()
            .and_then(|it| it.delay_time())
            .unwrap_or(std::time::Duration::from_millis(100))
            .max(std::time::Duration::from_millis(16));
        let st = Rc::clone(self);
        let id = glib::timeout_add_local_once(delay, move || {
            st.anim_source.borrow_mut().take();
            let next_pb = {
                if let Some(ref iter) = *st.anim_iter.borrow() {
                    iter.advance(std::time::SystemTime::now());
                    Some(iter.pixbuf())
                } else {
                    None
                }
            };
            if let Some(pb) = next_pb {
                *st.pixbuf.borrow_mut() = Some(pb);
                st.canvas.queue_draw();
                st.schedule_anim();
            }
        });
        *self.anim_source.borrow_mut() = Some(id);
    }

    fn load_index(self: &Rc<Self>, idx: usize) {
        self.stop_anim();
        let path_opt = self.files.borrow().get(idx).cloned();
        let Some(path) = path_opt else {
            *self.pixbuf.borrow_mut() = None;
            self.empty_stack.set_visible_child_name("empty");
            self.update_labels();
            return;
        };
        self.index.set(idx);
        self.rotation.set(0);
        self.flip_h.set(false);
        self.flip_v.set(false);
        self.pan_x.set(0.0);
        self.pan_y.set(0.0);
        self.fit_mode.set(true);

        match gdk_pixbuf::PixbufAnimation::from_file(&path) {
            Ok(anim) => {
                if anim.is_static_image() {
                    *self.pixbuf.borrow_mut() = anim.static_image();
                } else {
                    let iter = anim.iter(None);
                    *self.pixbuf.borrow_mut() = Some(iter.pixbuf());
                    *self.anim_iter.borrow_mut() = Some(iter);
                    self.schedule_anim();
                }
                self.empty_stack.set_visible_child_name("viewer");
                self.update_labels();
                self.canvas.queue_draw();
            }
            Err(err) => {
                app_common::show_error_dialog(
                    Some(&self.window),
                    "画像を開けません",
                    &format!("{}: {err}", path.display()),
                );
            }
        }
    }

    fn open_path(self: &Rc<Self>, path: PathBuf) {
        let siblings = scan_siblings(&path);
        let idx = siblings
            .iter()
            .position(|p| p == &path)
            .unwrap_or(0);
        *self.files.borrow_mut() = siblings;
        self.load_index(idx);
    }

    fn step(self: &Rc<Self>, delta: isize) {
        let len = self.files.borrow().len();
        if len == 0 {
            return;
        }
        let cur = self.index.get() as isize;
        let next = (cur + delta).rem_euclid(len as isize) as usize;
        self.load_index(next);
    }

    fn set_zoom(&self, factor: f64) {
        self.fit_mode.set(false);
        self.zoom.set(factor.clamp(0.05, 16.0));
        self.update_labels();
        self.canvas.queue_draw();
    }

    fn open_dialog(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title("画像を開く").build();
        let st = Rc::clone(self);
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |res| {
            if let Ok(file) = res {
                if let Some(path) = file.path() {
                    st.open_path(path);
                }
            }
        });
    }

    fn trash_current(self: &Rc<Self>) {
        let Some(path) = self.current_path() else {
            return;
        };
        let gfile = gio::File::for_path(&path);
        if let Err(err) = gfile.trash(gio::Cancellable::NONE) {
            app_common::show_error_dialog(
                Some(&self.window),
                "ゴミ箱へ移動できません",
                &format!("{err}"),
            );
            return;
        }
        let cur = self.index.get();
        let len = {
            let mut list = self.files.borrow_mut();
            if cur < list.len() {
                list.remove(cur);
            }
            list.len()
        };
        if len == 0 {
            self.stop_anim();
            *self.pixbuf.borrow_mut() = None;
            self.empty_stack.set_visible_child_name("empty");
            self.update_labels();
        } else {
            self.load_index(cur.min(len - 1));
        }
    }
}

fn install_style(display: Option<&gtk::gdk::Display>) -> Result<(), Vec<String>> {
    app_common::validate_css(STYLE_CSS)?;
    let provider = gtk::CssProvider::new();
    provider.load_from_string(STYLE_CSS);
    if let Some(disp) = display.cloned().or_else(gtk::gdk::Display::default) {
        glass::bind_color_scheme(&disp, &provider);
        gtk::style_context_add_provider_for_display(
            &disp,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        if let Some(glass_style) = glass::install(
            &disp,
            glass::find_settings("ringo-image-viewer"),
            GLASS_SELECTORS,
            GLASS_LIGHT_RGB,
            GLASS_DARK_RGB,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
        ) {
            std::mem::forget(glass_style);
        }
    }
    Ok(())
}

fn build_ui(app: &adw::Application, initial_file: Option<PathBuf>, smoke_test: bool) {
    let _ = install_style(gtk::gdk::Display::default().as_ref());

    let title_widget = adw::WindowTitle::new("画像ビューアー", "");
    let header = adw::HeaderBar::new();
    header.add_css_class("ringo-img-header");
    header.set_title_widget(Some(&title_widget));

    let open_btn = gtk::Button::from_icon_name("document-open-symbolic");
    open_btn.set_tooltip_text(Some("開く (Ctrl+O)"));
    header.pack_start(&open_btn);

    let info_label = gtk::Label::new(Some("画像が開かれていません"));
    info_label.set_selectable(true);
    info_label.set_xalign(0.0);
    info_label.set_margin_start(10);
    info_label.set_margin_end(10);
    info_label.set_margin_top(10);
    info_label.set_margin_bottom(10);
    let info_pop = gtk::Popover::new();
    info_pop.set_child(Some(&info_label));
    let info_btn = gtk::MenuButton::new();
    info_btn.set_icon_name("dialog-information-symbolic");
    info_btn.set_tooltip_text(Some("画像情報"));
    info_btn.set_popover(Some(&info_pop));
    header.pack_end(&info_btn);

    let trash_btn = gtk::Button::from_icon_name("user-trash-symbolic");
    trash_btn.set_tooltip_text(Some("ゴミ箱へ移動 (Delete)"));
    header.pack_end(&trash_btn);

    let fs_btn = gtk::Button::from_icon_name("view-fullscreen-symbolic");
    fs_btn.set_tooltip_text(Some("全画面 (F11)"));
    header.pack_end(&fs_btn);

    let canvas = gtk::DrawingArea::new();
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);

    // Floating bottom HUD
    let prev_btn = gtk::Button::from_icon_name("go-previous-symbolic");
    prev_btn.add_css_class("flat");
    let next_btn = gtk::Button::from_icon_name("go-next-symbolic");
    next_btn.add_css_class("flat");
    let zoom_out_btn = gtk::Button::from_icon_name("zoom-out-symbolic");
    zoom_out_btn.add_css_class("flat");
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.set_width_chars(5);
    let zoom_in_btn = gtk::Button::from_icon_name("zoom-in-symbolic");
    zoom_in_btn.add_css_class("flat");
    let fit_btn = gtk::Button::from_icon_name("zoom-fit-best-symbolic");
    fit_btn.add_css_class("flat");
    fit_btn.set_tooltip_text(Some("ウィンドウに合わせる (F)"));
    let rot_l_btn = gtk::Button::from_icon_name("object-rotate-left-symbolic");
    rot_l_btn.add_css_class("flat");
    rot_l_btn.set_tooltip_text(Some("左に回転 (L)"));
    let rot_r_btn = gtk::Button::from_icon_name("object-rotate-right-symbolic");
    rot_r_btn.add_css_class("flat");
    rot_r_btn.set_tooltip_text(Some("右に回転 (R)"));

    let hud = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    hud.add_css_class("ringo-img-hud");
    hud.set_halign(gtk::Align::Center);
    hud.set_valign(gtk::Align::End);
    hud.set_margin_bottom(14);
    for w in [
        prev_btn.upcast_ref::<gtk::Widget>(),
        next_btn.upcast_ref(),
        zoom_out_btn.upcast_ref(),
        zoom_label.upcast_ref(),
        zoom_in_btn.upcast_ref(),
        fit_btn.upcast_ref(),
        rot_l_btn.upcast_ref(),
        rot_r_btn.upcast_ref(),
    ] {
        hud.append(w);
    }

    let viewer_overlay = gtk::Overlay::new();
    viewer_overlay.set_child(Some(&canvas));
    viewer_overlay.add_overlay(&hud);

    let empty_page = adw::StatusPage::builder()
        .icon_name("image-x-generic-symbolic")
        .title("画像ビューアー")
        .description("画像ファイルをドラッグするか、「開く」から選択してください")
        .build();
    empty_page.add_css_class("ringo-img-empty");

    let empty_stack = gtk::Stack::new();
    empty_stack.add_named(&empty_page, Some("empty"));
    empty_stack.add_named(&viewer_overlay, Some("viewer"));
    empty_stack.set_visible_child_name("empty");

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&empty_stack));

    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("画像ビューアー")
        .default_width(960)
        .default_height(680)
        .content(&toolbar)
        .build();
    win.add_css_class("ringo-img-window");

    let state = Rc::new(ViewerState {
        window: win.clone(),
        title_widget,
        canvas: canvas.clone(),
        zoom_label,
        info_label,
        empty_stack,
        files: RefCell::new(Vec::new()),
        index: Cell::new(0),
        pixbuf: RefCell::new(None),
        anim_iter: RefCell::new(None),
        anim_source: RefCell::new(None),
        fit_mode: Cell::new(true),
        zoom: Cell::new(1.0),
        rotation: Cell::new(0),
        flip_h: Cell::new(false),
        flip_v: Cell::new(false),
        pan_x: Cell::new(0.0),
        pan_y: Cell::new(0.0),
        drag_start: Cell::new((0.0, 0.0)),
    });

    {
        let st = Rc::clone(&state);
        canvas.set_draw_func(move |_, cr, vw, vh| {
            let Some(ref pb) = *st.pixbuf.borrow() else {
                return;
            };
            let iw = pb.width() as f64;
            let ih = pb.height() as f64;
            let rot = st.rotation.get();
            let scale = if st.fit_mode.get() {
                let (rw, rh) = rotated_dimensions(iw, ih, rot);
                fit_scale(rw, rh, vw as f64, vh as f64)
            } else {
                st.zoom.get()
            };
            let _ = cr.save();
            cr.translate(vw as f64 / 2.0 + st.pan_x.get(), vh as f64 / 2.0 + st.pan_y.get());
            cr.rotate((rot as f64) * std::f64::consts::FRAC_PI_2);
            let sx = if st.flip_h.get() { -scale } else { scale };
            let sy = if st.flip_v.get() { -scale } else { scale };
            cr.scale(sx, sy);
            cr.set_source_pixbuf(pb, -iw / 2.0, -ih / 2.0);
            let _ = cr.paint();
            let _ = cr.restore();
        });
    }

    // Wire buttons
    {
        let st = Rc::clone(&state);
        open_btn.connect_clicked(move |_| st.open_dialog());
    }
    {
        let st = Rc::clone(&state);
        prev_btn.connect_clicked(move |_| st.step(-1));
    }
    {
        let st = Rc::clone(&state);
        next_btn.connect_clicked(move |_| st.step(1));
    }
    {
        let st = Rc::clone(&state);
        zoom_out_btn.connect_clicked(move |_| {
            let cur = st.current_scale();
            st.set_zoom(cur / 1.25);
        });
    }
    {
        let st = Rc::clone(&state);
        zoom_in_btn.connect_clicked(move |_| {
            let cur = st.current_scale();
            st.set_zoom(cur * 1.25);
        });
    }
    {
        let st = Rc::clone(&state);
        fit_btn.connect_clicked(move |_| {
            st.fit_mode.set(true);
            st.pan_x.set(0.0);
            st.pan_y.set(0.0);
            st.update_labels();
            st.canvas.queue_draw();
        });
    }
    {
        let st = Rc::clone(&state);
        rot_l_btn.connect_clicked(move |_| {
            st.rotation.set((st.rotation.get() + 3) % 4);
            st.update_labels();
            st.canvas.queue_draw();
        });
    }
    {
        let st = Rc::clone(&state);
        rot_r_btn.connect_clicked(move |_| {
            st.rotation.set((st.rotation.get() + 1) % 4);
            st.update_labels();
            st.canvas.queue_draw();
        });
    }
    {
        let st = Rc::clone(&state);
        trash_btn.connect_clicked(move |_| st.trash_current());
    }
    {
        let w = win.clone();
        fs_btn.connect_clicked(move |_| {
            if w.is_fullscreen() {
                w.unfullscreen();
            } else {
                w.fullscreen();
            }
        });
    }

    // Drag to pan
    let drag = gtk::GestureDrag::new();
    {
        let st = Rc::clone(&state);
        drag.connect_drag_begin(move |_, _, _| {
            st.drag_start.set((st.pan_x.get(), st.pan_y.get()));
        });
    }
    {
        let st = Rc::clone(&state);
        drag.connect_drag_update(move |_, ox, oy| {
            let (sx, sy) = st.drag_start.get();
            st.pan_x.set(sx + ox);
            st.pan_y.set(sy + oy);
            st.canvas.queue_draw();
        });
    }
    canvas.add_controller(drag);

    // Ctrl+Scroll zoom
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    {
        let st = Rc::clone(&state);
        scroll.connect_scroll(move |ctrl, _, dy| {
            if ctrl
                .current_event_state()
                .contains(gtk::gdk::ModifierType::CONTROL_MASK)
            {
                let factor = if dy < 0.0 { 1.15 } else { 1.0 / 1.15 };
                st.set_zoom(st.current_scale() * factor);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    canvas.add_controller(scroll);

    // Keyboard shortcuts
    let key_ctrl = gtk::EventControllerKey::new();
    {
        let st = Rc::clone(&state);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let ctrl = mods.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            match key {
                gtk::gdk::Key::Left => {
                    st.step(-1);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Right => {
                    st.step(1);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::plus | gtk::gdk::Key::equal => {
                    st.set_zoom(st.current_scale() * 1.25);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::minus => {
                    st.set_zoom(st.current_scale() / 1.25);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::_1 => {
                    st.set_zoom(1.0);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::_0 | gtk::gdk::Key::f | gtk::gdk::Key::F => {
                    st.fit_mode.set(true);
                    st.pan_x.set(0.0);
                    st.pan_y.set(0.0);
                    st.update_labels();
                    st.canvas.queue_draw();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::r | gtk::gdk::Key::R => {
                    st.rotation.set((st.rotation.get() + 1) % 4);
                    st.update_labels();
                    st.canvas.queue_draw();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::l | gtk::gdk::Key::L => {
                    st.rotation.set((st.rotation.get() + 3) % 4);
                    st.update_labels();
                    st.canvas.queue_draw();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::h | gtk::gdk::Key::H => {
                    st.flip_h.set(!st.flip_h.get());
                    st.canvas.queue_draw();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::v | gtk::gdk::Key::V => {
                    st.flip_v.set(!st.flip_v.get());
                    st.canvas.queue_draw();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::F11 => {
                    if st.window.is_fullscreen() {
                        st.window.unfullscreen();
                    } else {
                        st.window.fullscreen();
                    }
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Delete => {
                    st.trash_current();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::o if ctrl => {
                    st.open_dialog();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    win.add_controller(key_ctrl);

    if let Some(p) = initial_file {
        state.open_path(p);
    }

    win.present();

    if smoke_test {
        let app_clone = app.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
            app_clone.quit();
        });
    }
}

fn run_self_check() -> Result<(), String> {
    if gtk::init().is_ok() {
        app_common::validate_css(STYLE_CSS).map_err(|e| format!("CSS error: {}", e.join("; ")))?;
    }
    let s = fit_scale(1000.0, 500.0, 524.0, 524.0);
    if (s - 0.5).abs() > 1e-6 {
        return Err(format!("fit_scale mismatch: {s}"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut smoke_test = false;
    let mut file: Option<PathBuf> = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" => {
                println!("ringo-image-viewer {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("ringo-image-viewer [--self-check] [--smoke-test] [--version] [IMAGE]");
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                return match run_self_check() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("ringo-image-viewer self-check failed: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--smoke-test" => smoke_test = true,
            other => {
                if let Some(p) = other.strip_prefix("file://") {
                    file = Some(PathBuf::from(p));
                } else {
                    file = Some(PathBuf::from(other));
                }
            }
        }
    }

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(move |a| build_ui(a, file.clone(), smoke_test));
    let code = app.run_with_args::<&str>(&[]);
    if code.value() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_is_valid() {
        if gtk::init().is_err() {
            return;
        }
        assert!(app_common::validate_css(STYLE_CSS).is_ok());
    }
}
