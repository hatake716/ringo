//! Ringo PDF Viewer (`org.ringo.PdfViewer`) — GTK4 / libadwaita + Poppler PDF reader with Liquid Glass.

mod poppler;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;

use crate::poppler::{OpenError, PdfDocument, PopplerRect};

const APP_ID: &str = "org.ringo.PdfViewer";
const STYLE_CSS: &str = include_str!("style.css");
const GLASS_SELECTORS: &[&str] = &[".ringo-pdf-header", ".ringo-pdf-searchbar", ".ringo-pdf-sidebar"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (38, 41, 49);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ZoomMode {
    FitWidth,
    FitPage,
    Manual,
}

struct PdfState {
    window: adw::ApplicationWindow,
    title_widget: adw::WindowTitle,
    stack: gtk::Stack,
    canvas: gtk::DrawingArea,
    scroller: gtk::ScrolledWindow,
    sidebar_list: gtk::ListBox,
    page_entry: gtk::Entry,
    page_count_label: gtk::Label,
    zoom_label: gtk::Label,
    search_revealer: gtk::Revealer,
    search_entry: gtk::Entry,
    search_status: gtk::Label,
    doc: RefCell<Option<Rc<PdfDocument>>>,
    current_path: RefCell<Option<PathBuf>>,
    page_idx: Cell<usize>,
    zoom_mode: Cell<ZoomMode>,
    zoom: Cell<f64>,
    rotation: Cell<u8>,
    dark_invert: Cell<bool>,
    search_query: RefCell<String>,
    search_matches: RefCell<Vec<(usize, PopplerRect)>>,
    search_cursor: Cell<usize>,
}

impl PdfState {
    fn rotated_page_size(&self, w: f64, h: f64) -> (f64, f64) {
        if self.rotation.get() % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }

    fn effective_scale(&self, page_w: f64, page_h: f64) -> f64 {
        let (rw, rh) = self.rotated_page_size(page_w, page_h);
        let vw = (self.scroller.width() - 36).max(64) as f64;
        let vh = (self.scroller.height() - 36).max(64) as f64;
        match self.zoom_mode.get() {
            ZoomMode::FitWidth => (vw / rw).clamp(0.25, 6.0),
            ZoomMode::FitPage => (vw / rw).min(vh / rh).clamp(0.25, 6.0),
            ZoomMode::Manual => self.zoom.get().clamp(0.25, 6.0),
        }
    }

    fn update_canvas_size(&self) {
        let Some(ref doc) = *self.doc.borrow() else {
            return;
        };
        let Some(page) = doc.page(self.page_idx.get()) else {
            return;
        };
        let (pw, ph) = page.size();
        let (rw, rh) = self.rotated_page_size(pw, ph);
        let scale = self.effective_scale(pw, ph);
        self.canvas
            .set_content_width((rw * scale).ceil() as i32 + 24);
        self.canvas
            .set_content_height((rh * scale).ceil() as i32 + 24);
        self.zoom_label
            .set_label(&format!("{}%", (scale * 100.0).round() as i32));
        self.canvas.queue_draw();
    }

    fn set_page(&self, idx: usize) {
        let Some(ref doc) = *self.doc.borrow() else {
            return;
        };
        let count = doc.n_pages();
        if count == 0 {
            return;
        }
        let clamped = idx.min(count - 1);
        self.page_idx.set(clamped);
        self.page_entry.set_text(&(clamped + 1).to_string());
        self.page_count_label.set_label(&format!("/ {count}"));
        if let Some(row) = self.sidebar_list.row_at_index(clamped as i32) {
            self.sidebar_list.select_row(Some(&row));
        }
        self.scroller.vadjustment().set_value(0.0);
        self.update_canvas_size();
    }

    fn rebuild_sidebar(self: &Rc<Self>, doc: &Rc<PdfDocument>) {
        app_common::clear_listbox(&self.sidebar_list);
        let n = doc.n_pages();
        for i in 0..n {
            let thumb = gtk::DrawingArea::new();
            thumb.set_content_width(116);
            thumb.set_content_height(148);
            let doc_c = Rc::clone(doc);
            thumb.set_draw_func(move |_, cr, tw, th| {
                let Some(page) = doc_c.page(i) else {
                    return;
                };
                let (pw, ph) = page.size();
                let s = ((tw as f64 - 8.0) / pw).min((th as f64 - 8.0) / ph);
                let ox = (tw as f64 - pw * s) / 2.0;
                let oy = (th as f64 - ph * s) / 2.0;
                cr.set_source_rgb(1.0, 1.0, 1.0);
                cr.rectangle(ox, oy, pw * s, ph * s);
                let _ = cr.fill();
                let _ = cr.save();
                cr.translate(ox, oy);
                cr.scale(s, s);
                page.render(cr);
                let _ = cr.restore();
            });

            let num_lbl = gtk::Label::new(Some(&(i + 1).to_string()));
            num_lbl.add_css_class("caption");
            num_lbl.add_css_class("dimmed");
            let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
            col.set_halign(gtk::Align::Center);
            col.append(&thumb);
            col.append(&num_lbl);

            let row = gtk::ListBoxRow::new();
            row.add_css_class("ringo-pdf-thumb-row");
            row.set_child(Some(&col));
            self.sidebar_list.append(&row);
        }
    }

    fn load_document(self: &Rc<Self>, path: PathBuf, password: Option<&str>) {
        match PdfDocument::open_path(&path, password) {
            Ok(doc) => {
                let doc = Rc::new(doc);
                let title = doc
                    .title()
                    .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "PDF ビューアー".to_string());
                self.title_widget.set_title(&title);
                self.title_widget
                    .set_subtitle(&format!("{} ページ", doc.n_pages()));
                *self.current_path.borrow_mut() = Some(path);
                *self.doc.borrow_mut() = Some(Rc::clone(&doc));
                self.search_matches.borrow_mut().clear();
                self.search_status.set_label("");
                self.rotation.set(0);
                self.rebuild_sidebar(&doc);
                self.stack.set_visible_child_name("viewer");
                self.set_page(0);
            }
            Err(OpenError::Encrypted) => {
                self.prompt_password(path);
            }
            Err(OpenError::Other(msg)) => {
                app_common::show_error_dialog(
                    Some(&self.window),
                    "PDF を開けません",
                    &format!("{}: {msg}", path.display()),
                );
            }
        }
    }

    fn prompt_password(self: &Rc<Self>, path: PathBuf) {
        let entry = gtk::PasswordEntry::new();
        entry.set_show_peek_icon(true);
        let dlg = adw::AlertDialog::new(
            Some("パスワードで保護された PDF"),
            Some("開くにはパスワードを入力してください。"),
        );
        dlg.set_extra_child(Some(&entry));
        dlg.add_response("cancel", "キャンセル");
        dlg.add_response("unlock", "開く");
        dlg.set_response_appearance("unlock", adw::ResponseAppearance::Suggested);
        dlg.set_default_response(Some("unlock"));
        let st = Rc::clone(self);
        dlg.choose(&self.window, gio::Cancellable::NONE, move |resp| {
            if resp == "unlock" {
                let pw = entry.text().to_string();
                st.load_document(path.clone(), Some(&pw));
            }
        });
    }

    fn open_dialog(self: &Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF ドキュメント"));
        filter.add_mime_type("application/pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("PDF を開く")
            .filters(&filters)
            .build();
        let st = Rc::clone(self);
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |res| {
            if let Ok(file) = res {
                if let Some(path) = file.path() {
                    st.load_document(path, None);
                }
            }
        });
    }

    fn run_search(&self, query: &str) {
        *self.search_query.borrow_mut() = query.to_string();
        let mut hits = Vec::new();
        if !query.is_empty() {
            if let Some(ref doc) = *self.doc.borrow() {
                for i in 0..doc.n_pages() {
                    if let Some(page) = doc.page(i) {
                        for rect in page.find_text(query) {
                            hits.push((i, rect));
                        }
                    }
                }
            }
        }
        let count = hits.len();
        *self.search_matches.borrow_mut() = hits;
        self.search_cursor.set(0);
        if query.is_empty() {
            self.search_status.set_label("");
        } else if count == 0 {
            self.search_status.set_label("該当なし");
        } else {
            self.search_status.set_label(&format!("1 / {count}"));
            let target_page = self.search_matches.borrow()[0].0;
            if target_page != self.page_idx.get() {
                self.set_page(target_page);
            }
        }
        self.canvas.queue_draw();
    }

    fn search_step(&self, delta: isize) {
        let len = self.search_matches.borrow().len();
        if len == 0 {
            return;
        }
        let next = (self.search_cursor.get() as isize + delta).rem_euclid(len as isize) as usize;
        self.search_cursor.set(next);
        self.search_status
            .set_label(&format!("{} / {len}", next + 1));
        let target_page = self.search_matches.borrow()[next].0;
        if target_page != self.page_idx.get() {
            self.set_page(target_page);
        } else {
            self.canvas.queue_draw();
        }
    }

    fn copy_page_text(&self) {
        let Some(ref doc) = *self.doc.borrow() else {
            return;
        };
        let Some(page) = doc.page(self.page_idx.get()) else {
            return;
        };
        let txt = page.text();
        if let Some(disp) = gtk::gdk::Display::default() {
            disp.clipboard().set_text(&txt);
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
            glass::find_settings("ringo-pdf-viewer"),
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

    let title_widget = adw::WindowTitle::new("PDF ビューアー", "");
    let header = adw::HeaderBar::new();
    header.add_css_class("ringo-pdf-header");
    header.set_title_widget(Some(&title_widget));

    let sidebar_btn = gtk::ToggleButton::new();
    sidebar_btn.set_icon_name("sidebar-show-symbolic");
    sidebar_btn.set_active(true);
    sidebar_btn.set_tooltip_text(Some("サムネイル"));
    let open_btn = gtk::Button::from_icon_name("document-open-symbolic");
    open_btn.set_tooltip_text(Some("開く (Ctrl+O)"));
    let prev_btn = gtk::Button::from_icon_name("go-previous-symbolic");
    let page_entry = gtk::Entry::new();
    page_entry.add_css_class("ringo-pdf-page-entry");
    page_entry.set_width_chars(3);
    page_entry.set_max_width_chars(5);
    gtk::prelude::EditableExt::set_alignment(&page_entry, 0.5);
    let page_count_label = gtk::Label::new(Some("/ 0"));
    page_count_label.add_css_class("dimmed");
    let next_btn = gtk::Button::from_icon_name("go-next-symbolic");
    header.pack_start(&sidebar_btn);
    header.pack_start(&open_btn);
    header.pack_start(&prev_btn);
    header.pack_start(&page_entry);
    header.pack_start(&page_count_label);
    header.pack_start(&next_btn);

    let zoom_out_btn = gtk::Button::from_icon_name("zoom-out-symbolic");
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.set_width_chars(5);
    let zoom_in_btn = gtk::Button::from_icon_name("zoom-in-symbolic");
    let fit_btn = gtk::Button::from_icon_name("zoom-fit-best-symbolic");
    fit_btn.set_tooltip_text(Some("幅に合わせる / ページに合わせる"));
    let rot_btn = gtk::Button::from_icon_name("object-rotate-right-symbolic");
    rot_btn.set_tooltip_text(Some("90° 回転 (R)"));
    let invert_btn = gtk::ToggleButton::new();
    invert_btn.set_icon_name("display-brightness-symbolic");
    invert_btn.set_tooltip_text(Some("ダーク反転表示 (I)"));
    let search_btn = gtk::Button::from_icon_name("system-search-symbolic");
    search_btn.set_tooltip_text(Some("検索 (Ctrl+F)"));
    header.pack_end(&search_btn);
    header.pack_end(&invert_btn);
    header.pack_end(&rot_btn);
    header.pack_end(&fit_btn);
    header.pack_end(&zoom_in_btn);
    header.pack_end(&zoom_label);
    header.pack_end(&zoom_out_btn);

    // Search bar
    let search_entry = gtk::Entry::new();
    search_entry.set_placeholder_text(Some("PDF 内を検索..."));
    search_entry.set_hexpand(true);
    let s_prev = gtk::Button::from_icon_name("go-up-symbolic");
    let s_next = gtk::Button::from_icon_name("go-down-symbolic");
    let search_status = gtk::Label::new(Some(""));
    search_status.add_css_class("dimmed");
    let s_close = gtk::Button::from_icon_name("window-close-symbolic");
    s_close.add_css_class("flat");
    let s_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    s_box.add_css_class("ringo-pdf-searchbar");
    s_box.append(&search_entry);
    s_box.append(&s_prev);
    s_box.append(&s_next);
    s_box.append(&search_status);
    s_box.append(&s_close);
    let search_revealer = gtk::Revealer::new();
    search_revealer.set_child(Some(&s_box));
    search_revealer.set_reveal_child(false);

    // Sidebar thumbnails
    let sidebar_list = gtk::ListBox::new();
    sidebar_list.set_selection_mode(gtk::SelectionMode::Single);
    let sidebar_scroll = gtk::ScrolledWindow::new();
    sidebar_scroll.add_css_class("ringo-pdf-sidebar");
    sidebar_scroll.set_child(Some(&sidebar_list));

    // Main canvas
    let canvas = gtk::DrawingArea::new();
    canvas.set_halign(gtk::Align::Center);
    canvas.set_valign(gtk::Align::Start);
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_hexpand(true);
    scroller.set_vexpand(true);
    scroller.set_child(Some(&canvas));

    let empty_page = adw::StatusPage::builder()
        .icon_name("application-pdf-symbolic")
        .title("PDF ビューアー")
        .description("「開く」から PDF ファイルを選択してください")
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&empty_page, Some("empty"));
    stack.add_named(&scroller, Some("viewer"));
    stack.set_visible_child_name("empty");

    let split = adw::OverlaySplitView::new();
    split.set_min_sidebar_width(148.0);
    split.set_max_sidebar_width(220.0);
    split.set_sidebar(Some(&sidebar_scroll));
    split.set_content(Some(&stack));
    sidebar_btn
        .bind_property("active", &split, "show-sidebar")
        .bidirectional()
        .sync_create()
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&search_revealer);
    toolbar.set_content(Some(&split));

    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("PDF ビューアー")
        .default_width(1040)
        .default_height(780)
        .content(&toolbar)
        .build();
    win.add_css_class("ringo-pdf-window");

    let state = Rc::new(PdfState {
        window: win.clone(),
        title_widget,
        stack,
        canvas: canvas.clone(),
        scroller: scroller.clone(),
        sidebar_list: sidebar_list.clone(),
        page_entry: page_entry.clone(),
        page_count_label,
        zoom_label,
        search_revealer: search_revealer.clone(),
        search_entry: search_entry.clone(),
        search_status,
        doc: RefCell::new(None),
        current_path: RefCell::new(None),
        page_idx: Cell::new(0),
        zoom_mode: Cell::new(ZoomMode::FitWidth),
        zoom: Cell::new(1.0),
        rotation: Cell::new(0),
        dark_invert: Cell::new(false),
        search_query: RefCell::new(String::new()),
        search_matches: RefCell::new(Vec::new()),
        search_cursor: Cell::new(0),
    });

    // Draw current page + search highlights
    {
        let st = Rc::clone(&state);
        canvas.set_draw_func(move |_, cr, cw, ch| {
            let Some(ref doc) = *st.doc.borrow() else {
                return;
            };
            let idx = st.page_idx.get();
            let Some(page) = doc.page(idx) else {
                return;
            };
            let (pw, ph) = page.size();
            let rot = st.rotation.get();
            let scale = st.effective_scale(pw, ph);

            let _ = cr.save();
            cr.translate(cw as f64 / 2.0, ch as f64 / 2.0);
            cr.rotate((rot as f64) * std::f64::consts::FRAC_PI_2);
            cr.scale(scale, scale);
            cr.translate(-pw / 2.0, -ph / 2.0);

            // Subtle page paper
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.rectangle(0.0, 0.0, pw, ph);
            let _ = cr.fill();

            page.render(cr);

            // Highlight search matches on current page
            let matches = st.search_matches.borrow();
            let active_cur = st.search_cursor.get();
            for (m_i, &(m_page, rect)) in matches.iter().enumerate() {
                if m_page == idx {
                    if m_i == active_cur {
                        cr.set_source_rgba(1.0, 0.62, 0.04, 0.45);
                    } else {
                        cr.set_source_rgba(1.0, 0.85, 0.15, 0.35);
                    }
                    cr.rectangle(rect.x1, rect.y1, rect.x2 - rect.x1, rect.y2 - rect.y1);
                    let _ = cr.fill();
                }
            }
            drop(matches);

            if st.dark_invert.get() {
                cr.set_operator(cairo::Operator::Difference);
                cr.set_source_rgb(1.0, 1.0, 1.0);
                cr.rectangle(0.0, 0.0, pw, ph);
                let _ = cr.fill();
            }

            let _ = cr.restore();
        });
    }

    // Recompute fit zoom when scroller resizes
    {
        let st = Rc::clone(&state);
        scroller.connect_notify_local(Some("width"), move |_, _| {
            if st.zoom_mode.get() != ZoomMode::Manual {
                st.update_canvas_size();
            }
        });
    }

    // Wire sidebar selection
    {
        let st = Rc::clone(&state);
        sidebar_list.connect_row_activated(move |_, row| {
            let idx = row.index();
            if idx >= 0 {
                st.set_page(idx as usize);
            }
        });
    }

    // Wire header actions
    {
        let st = Rc::clone(&state);
        open_btn.connect_clicked(move |_| st.open_dialog());
    }
    {
        let st = Rc::clone(&state);
        prev_btn.connect_clicked(move |_| {
            let cur = st.page_idx.get();
            if cur > 0 {
                st.set_page(cur - 1);
            }
        });
    }
    {
        let st = Rc::clone(&state);
        next_btn.connect_clicked(move |_| {
            st.set_page(st.page_idx.get() + 1);
        });
    }
    {
        let st = Rc::clone(&state);
        page_entry.connect_activate(move |e| {
            if let Ok(n) = e.text().trim().parse::<usize>() {
                if n >= 1 {
                    st.set_page(n - 1);
                }
            }
        });
    }
    {
        let st = Rc::clone(&state);
        zoom_out_btn.connect_clicked(move |_| {
            let base = st
                .doc
                .borrow()
                .as_ref()
                .and_then(|d| d.page(st.page_idx.get()))
                .map(|p| {
                    let (w, h) = p.size();
                    st.effective_scale(w, h)
                })
                .unwrap_or(st.zoom.get());
            st.zoom_mode.set(ZoomMode::Manual);
            st.zoom.set((base / 1.2).clamp(0.25, 6.0));
            st.update_canvas_size();
        });
    }
    {
        let st = Rc::clone(&state);
        zoom_in_btn.connect_clicked(move |_| {
            let base = st
                .doc
                .borrow()
                .as_ref()
                .and_then(|d| d.page(st.page_idx.get()))
                .map(|p| {
                    let (w, h) = p.size();
                    st.effective_scale(w, h)
                })
                .unwrap_or(st.zoom.get());
            st.zoom_mode.set(ZoomMode::Manual);
            st.zoom.set((base * 1.2).clamp(0.25, 6.0));
            st.update_canvas_size();
        });
    }
    {
        let st = Rc::clone(&state);
        fit_btn.connect_clicked(move |_| {
            let next = match st.zoom_mode.get() {
                ZoomMode::FitWidth => ZoomMode::FitPage,
                _ => ZoomMode::FitWidth,
            };
            st.zoom_mode.set(next);
            st.update_canvas_size();
        });
    }
    {
        let st = Rc::clone(&state);
        rot_btn.connect_clicked(move |_| {
            st.rotation.set((st.rotation.get() + 1) % 4);
            st.update_canvas_size();
        });
    }
    {
        let st = Rc::clone(&state);
        invert_btn.connect_toggled(move |b| {
            st.dark_invert.set(b.is_active());
            st.canvas.queue_draw();
        });
    }
    {
        let st = Rc::clone(&state);
        search_btn.connect_clicked(move |_| {
            st.search_revealer.set_reveal_child(true);
            st.search_entry.grab_focus();
        });
    }
    {
        let st = Rc::clone(&state);
        s_close.connect_clicked(move |_| {
            st.search_revealer.set_reveal_child(false);
            st.run_search("");
        });
    }
    {
        let st = Rc::clone(&state);
        search_entry.connect_activate(move |e| st.run_search(&e.text()));
    }
    {
        let st = Rc::clone(&state);
        s_prev.connect_clicked(move |_| st.search_step(-1));
    }
    {
        let st = Rc::clone(&state);
        s_next.connect_clicked(move |_| st.search_step(1));
    }

    // Keyboard shortcuts
    let key_ctrl = gtk::EventControllerKey::new();
    {
        let st = Rc::clone(&state);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let ctrl = mods.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gtk::gdk::ModifierType::SHIFT_MASK);
            match key {
                gtk::gdk::Key::Page_Up | gtk::gdk::Key::Left if !st.search_entry.has_focus() => {
                    let cur = st.page_idx.get();
                    if cur > 0 {
                        st.set_page(cur - 1);
                    }
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Page_Down | gtk::gdk::Key::Right if !st.search_entry.has_focus() => {
                    st.set_page(st.page_idx.get() + 1);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Home if !st.search_entry.has_focus() => {
                    st.set_page(0);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::End if !st.search_entry.has_focus() => {
                    if let Some(ref d) = *st.doc.borrow() {
                        if d.n_pages() > 0 {
                            st.set_page(d.n_pages() - 1);
                        }
                    }
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::f if ctrl => {
                    st.search_revealer.set_reveal_child(true);
                    st.search_entry.grab_focus();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::o if ctrl => {
                    st.open_dialog();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::C | gtk::gdk::Key::c if ctrl && shift => {
                    st.copy_page_text();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::r | gtk::gdk::Key::R if !st.search_entry.has_focus() => {
                    st.rotation.set((st.rotation.get() + 1) % 4);
                    st.update_canvas_size();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::i | gtk::gdk::Key::I if !st.search_entry.has_focus() => {
                    let next = !st.dark_invert.get();
                    st.dark_invert.set(next);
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
                gtk::gdk::Key::Escape if st.search_revealer.reveals_child() => {
                    st.search_revealer.set_reveal_child(false);
                    st.run_search("");
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    win.add_controller(key_ctrl);

    if let Some(p) = initial_file {
        state.load_document(p, None);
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
    let r = poppler::pdf_rect_to_cairo(
        PopplerRect {
            x1: 0.0,
            y1: 10.0,
            x2: 50.0,
            y2: 30.0,
        },
        100.0,
    );
    if (r.y1 - 70.0).abs() > 1e-6 || (r.y2 - 90.0).abs() > 1e-6 {
        return Err("pdf_rect_to_cairo mismatch".to_string());
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut smoke_test = false;
    let mut file: Option<PathBuf> = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" => {
                println!("ringo-pdf-viewer {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("ringo-pdf-viewer [--self-check] [--smoke-test] [--version] [PDF]");
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                return match run_self_check() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("ringo-pdf-viewer self-check failed: {e}");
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
