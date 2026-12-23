//! Ringo Text Editor (`org.ringo.TextEditor`) — Multi-tab GTK4 / libadwaita editor with Liquid Glass.

mod doc;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;

use crate::doc::{compute_stats, find_all_ranges, load_file_utf8, replace_all, save_file_utf8};

const APP_ID: &str = "org.ringo.TextEditor";
const STYLE_CSS: &str = include_str!("style.css");
const GLASS_SELECTORS: &[&str] = &[
    ".ringo-editor-header",
    ".ringo-editor-tabbar",
    ".ringo-editor-statusbar",
    ".ringo-editor-findbar",
];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (38, 41, 49);

struct EditorTab {
    page: adw::TabPage,
    view: gtk::TextView,
    path: RefCell<Option<PathBuf>>,
    dirty: Cell<bool>,
    suppress_dirty: Cell<bool>,
}

impl EditorTab {
    fn update_title(&self) {
        let base = self
            .path
            .borrow()
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "無題".to_string());
        if self.dirty.get() {
            self.page.set_title(&format!("• {base}"));
        } else {
            self.page.set_title(&base);
        }
    }

    fn text(&self) -> String {
        app_common::get_textview_text(&self.view)
    }

    fn set_text_clean(&self, text: &str) {
        self.suppress_dirty.set(true);
        app_common::set_textview_text(&self.view, text);
        self.suppress_dirty.set(false);
        self.dirty.set(false);
        self.update_title();
    }
}

struct EditorState {
    window: adw::ApplicationWindow,
    tab_view: adw::TabView,
    status_label: gtk::Label,
    find_revealer: gtk::Revealer,
    find_entry: gtk::Entry,
    replace_entry: gtk::Entry,
    case_check: gtk::CheckButton,
    find_status: gtk::Label,
    wrap_enabled: Cell<bool>,
    font_size_pt: Cell<i32>,
    font_provider: gtk::CssProvider,
    tabs: RefCell<Vec<Rc<EditorTab>>>,
}

impl EditorState {
    fn apply_font_size(&self) {
        let pt = self.font_size_pt.get().clamp(8, 36);
        self.font_size_pt.set(pt);
        self.font_provider.load_from_string(&format!(
            "textview.ringo-editor-view {{ font-size: {pt}pt; }}"
        ));
    }

    fn active_tab(&self) -> Option<Rc<EditorTab>> {
        let selected = self.tab_view.selected_page()?;
        self.tabs
            .borrow()
            .iter()
            .find(|t| t.page == selected)
            .cloned()
    }

    fn update_status(&self) {
        let Some(tab) = self.active_tab() else {
            self.status_label.set_label("");
            return;
        };
        let buf = tab.view.buffer();
        let iter = buf.iter_at_offset(buf.cursor_position());
        let line = iter.line() + 1;
        let col = iter.line_offset() + 1;
        let stats = compute_stats(&tab.text());
        let dirty_tag = if tab.dirty.get() { "変更あり" } else { "保存済み" };
        self.status_label.set_label(&format!(
            "行 {line}, 列 {col}  ·  {} 行 / {} 文字  ·  UTF-8  ·  {dirty_tag}",
            stats.lines, stats.chars
        ));
    }

    fn add_tab(self: &Rc<Self>, path: Option<PathBuf>, content: &str) -> Rc<EditorTab> {
        let tv = gtk::TextView::new();
        tv.add_css_class("ringo-editor-view");
        tv.set_monospace(true);
        tv.set_left_margin(14);
        tv.set_right_margin(14);
        tv.set_top_margin(12);
        tv.set_bottom_margin(12);
        tv.set_wrap_mode(if self.wrap_enabled.get() {
            gtk::WrapMode::WordChar
        } else {
            gtk::WrapMode::None
        });

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_hexpand(true);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&tv));

        let page = self.tab_view.append(&scroll);
        let tab = Rc::new(EditorTab {
            page: page.clone(),
            view: tv.clone(),
            path: RefCell::new(path),
            dirty: Cell::new(false),
            suppress_dirty: Cell::new(false),
        });
        tab.set_text_clean(content);

        let buf = tv.buffer();
        {
            let st = Rc::clone(self);
            let t = Rc::clone(&tab);
            buf.connect_changed(move |_| {
                if !t.suppress_dirty.get() && !t.dirty.get() {
                    t.dirty.set(true);
                    t.update_title();
                }
                st.update_status();
            });
        }
        {
            let st = Rc::clone(self);
            buf.connect_cursor_position_notify(move |_| {
                st.update_status();
            });
        }

        self.tabs.borrow_mut().push(Rc::clone(&tab));
        self.tab_view.set_selected_page(&page);
        self.update_status();
        tv.grab_focus();
        tab
    }

    fn open_path(self: &Rc<Self>, path: PathBuf) {
        if let Some(existing) = self
            .tabs
            .borrow()
            .iter()
            .find(|t| t.path.borrow().as_ref() == Some(&path))
            .cloned()
        {
            self.tab_view.set_selected_page(&existing.page);
            return;
        }
        match load_file_utf8(&path) {
            Ok(content) => {
                // Replace single empty untouched tab if present
                let replace_existing = {
                    let tabs = self.tabs.borrow();
                    if tabs.len() == 1
                        && tabs[0].path.borrow().is_none()
                        && !tabs[0].dirty.get()
                        && tabs[0].text().is_empty()
                    {
                        Some(Rc::clone(&tabs[0]))
                    } else {
                        None
                    }
                };
                if let Some(t) = replace_existing {
                    *t.path.borrow_mut() = Some(path);
                    t.set_text_clean(&content);
                    self.update_status();
                } else {
                    self.add_tab(Some(path), &content);
                }
            }
            Err(err) => {
                app_common::show_error_dialog(Some(&self.window), "ファイルを開けません", &err);
            }
        }
    }

    fn open_dialog(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title("ファイルを開く").build();
        let st = Rc::clone(self);
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |res| {
            if let Ok(file) = res {
                if let Some(path) = file.path() {
                    st.open_path(path);
                }
            }
        });
    }

    fn save_tab(self: &Rc<Self>, tab: &Rc<EditorTab>, force_as: bool) {
        let target = if force_as {
            None
        } else {
            tab.path.borrow().clone()
        };
        if let Some(path) = target {
            match save_file_utf8(&path, &tab.text()) {
                Ok(()) => {
                    tab.dirty.set(false);
                    tab.update_title();
                    self.update_status();
                }
                Err(err) => {
                    app_common::show_error_dialog(Some(&self.window), "保存できません", &err);
                }
            }
        } else {
            let dialog = gtk::FileDialog::builder().title("名前を付けて保存").build();
            let st = Rc::clone(self);
            let t = Rc::clone(tab);
            dialog.save(Some(&self.window), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        match save_file_utf8(&path, &t.text()) {
                            Ok(()) => {
                                *t.path.borrow_mut() = Some(path);
                                t.dirty.set(false);
                                t.update_title();
                                st.update_status();
                            }
                            Err(err) => {
                                app_common::show_error_dialog(
                                    Some(&st.window),
                                    "保存できません",
                                    &err,
                                );
                            }
                        }
                    }
                }
            });
        }
    }

    fn find_step(&self, forward: bool) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let needle = self.find_entry.text().to_string();
        if needle.is_empty() {
            self.find_status.set_label("");
            return;
        }
        let text = tab.text();
        let ranges = find_all_ranges(&text, &needle, self.case_check.is_active());
        if ranges.is_empty() {
            self.find_status.set_label("見つかりません");
            return;
        }
        let buf = tab.view.buffer();
        let cur = buf.cursor_position() as usize;
        let idx = if forward {
            ranges.iter().position(|&(s, _)| s > cur).unwrap_or(0)
        } else {
            ranges
                .iter()
                .rposition(|&(s, _)| s < cur)
                .unwrap_or(ranges.len() - 1)
        };
        let (s, e) = ranges[idx];
        let start_it = buf.iter_at_offset(s as i32);
        let mut end_it = buf.iter_at_offset(e as i32);
        buf.select_range(&start_it, &end_it);
        tab.view.scroll_to_iter(&mut end_it, 0.1, false, 0.0, 0.5);
        self.find_status
            .set_label(&format!("{} / {}", idx + 1, ranges.len()));
    }

    fn do_replace_all(&self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let needle = self.find_entry.text().to_string();
        if needle.is_empty() {
            return;
        }
        let rep = self.replace_entry.text().to_string();
        let (new_text, count) = replace_all(&tab.text(), &needle, &rep, self.case_check.is_active());
        if count > 0 {
            tab.view.buffer().set_text(&new_text);
            self.find_status.set_label(&format!("{count} 件置換"));
        } else {
            self.find_status.set_label("該当なし");
        }
    }

    fn toggle_wrap(&self) {
        let next = !self.wrap_enabled.get();
        self.wrap_enabled.set(next);
        let mode = if next {
            gtk::WrapMode::WordChar
        } else {
            gtk::WrapMode::None
        };
        for t in self.tabs.borrow().iter() {
            t.view.set_wrap_mode(mode);
        }
    }
}

fn install_style(display: Option<&gtk::gdk::Display>) -> Result<gtk::CssProvider, Vec<String>> {
    app_common::validate_css(STYLE_CSS)?;
    let provider = gtk::CssProvider::new();
    provider.load_from_string(STYLE_CSS);
    let font_provider = gtk::CssProvider::new();
    font_provider.load_from_string("textview.ringo-editor-view { font-size: 11pt; }");

    if let Some(disp) = display.cloned().or_else(gtk::gdk::Display::default) {
        glass::bind_color_scheme(&disp, &provider);
        gtk::style_context_add_provider_for_display(
            &disp,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        gtk::style_context_add_provider_for_display(
            &disp,
            &font_provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
        );
        if let Some(glass_style) = glass::install(
            &disp,
            glass::find_settings("ringo-text-editor"),
            GLASS_SELECTORS,
            GLASS_LIGHT_RGB,
            GLASS_DARK_RGB,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
        ) {
            std::mem::forget(glass_style);
        }
    }
    Ok(font_provider)
}

fn build_window(app: &adw::Application, initial_files: &[PathBuf], smoke_test: bool) {
    let font_provider = install_style(gtk::gdk::Display::default().as_ref())
        .unwrap_or_else(|_| gtk::CssProvider::new());

    let tab_view = adw::TabView::new();
    let tab_bar = adw::TabBar::new();
    tab_bar.add_css_class("ringo-editor-tabbar");
    tab_bar.set_view(Some(&tab_view));

    let status_label = gtk::Label::new(Some(""));
    status_label.set_xalign(0.0);
    status_label.set_hexpand(true);
    let status_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_bar.add_css_class("ringo-editor-statusbar");
    status_bar.append(&status_label);

    let find_entry = gtk::Entry::new();
    find_entry.set_placeholder_text(Some("検索..."));
    find_entry.set_hexpand(true);
    let replace_entry = gtk::Entry::new();
    replace_entry.set_placeholder_text(Some("置換..."));
    replace_entry.set_hexpand(true);
    let case_check = gtk::CheckButton::with_label("Aa");
    case_check.set_tooltip_text(Some("大文字・小文字を区別"));
    let find_status = gtk::Label::new(Some(""));
    find_status.add_css_class("dimmed");
    let prev_btn = gtk::Button::from_icon_name("go-up-symbolic");
    let next_btn = gtk::Button::from_icon_name("go-down-symbolic");
    let rep_all_btn = gtk::Button::with_label("すべて置換");
    let close_find_btn = gtk::Button::from_icon_name("window-close-symbolic");
    close_find_btn.add_css_class("flat");

    let find_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    find_box.add_css_class("ringo-editor-findbar");
    find_box.append(&find_entry);
    find_box.append(&prev_btn);
    find_box.append(&next_btn);
    find_box.append(&case_check);
    find_box.append(&replace_entry);
    find_box.append(&rep_all_btn);
    find_box.append(&find_status);
    find_box.append(&close_find_btn);

    let find_revealer = gtk::Revealer::new();
    find_revealer.set_child(Some(&find_box));
    find_revealer.set_reveal_child(false);

    let header = adw::HeaderBar::new();
    header.add_css_class("ringo-editor-header");
    let new_btn = gtk::Button::from_icon_name("tab-new-symbolic");
    new_btn.set_tooltip_text(Some("新規タブ (Ctrl+N)"));
    let open_btn = gtk::Button::from_icon_name("document-open-symbolic");
    open_btn.set_tooltip_text(Some("開く (Ctrl+O)"));
    let save_btn = gtk::Button::from_icon_name("document-save-symbolic");
    save_btn.set_tooltip_text(Some("保存 (Ctrl+S)"));
    header.pack_start(&new_btn);
    header.pack_start(&open_btn);
    header.pack_start(&save_btn);

    let wrap_btn = gtk::ToggleButton::new();
    wrap_btn.set_icon_name("format-justify-left-symbolic");
    wrap_btn.set_active(true);
    wrap_btn.set_tooltip_text(Some("右端で折り返す"));
    let find_btn = gtk::Button::from_icon_name("system-search-symbolic");
    find_btn.set_tooltip_text(Some("検索と置換 (Ctrl+F)"));
    header.pack_end(&find_btn);
    header.pack_end(&wrap_btn);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&tab_bar);
    toolbar.add_top_bar(&find_revealer);
    toolbar.set_content(Some(&tab_view));
    toolbar.add_bottom_bar(&status_bar);

    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("テキストエディター")
        .default_width(880)
        .default_height(640)
        .content(&toolbar)
        .build();
    win.add_css_class("ringo-editor-window");

    let state = Rc::new(EditorState {
        window: win.clone(),
        tab_view: tab_view.clone(),
        status_label,
        find_revealer: find_revealer.clone(),
        find_entry: find_entry.clone(),
        replace_entry,
        case_check,
        find_status,
        wrap_enabled: Cell::new(true),
        font_size_pt: Cell::new(11),
        font_provider,
        tabs: RefCell::new(Vec::new()),
    });

    {
        let st = Rc::clone(&state);
        new_btn.connect_clicked(move |_| {
            st.add_tab(None, "");
        });
    }
    {
        let st = Rc::clone(&state);
        open_btn.connect_clicked(move |_| st.open_dialog());
    }
    {
        let st = Rc::clone(&state);
        save_btn.connect_clicked(move |_| {
            if let Some(tab) = st.active_tab() {
                st.save_tab(&tab, false);
            }
        });
    }
    {
        let st = Rc::clone(&state);
        wrap_btn.connect_toggled(move |_| st.toggle_wrap());
    }
    {
        let st = Rc::clone(&state);
        find_btn.connect_clicked(move |_| {
            let show = !st.find_revealer.reveals_child();
            st.find_revealer.set_reveal_child(show);
            if show {
                st.find_entry.grab_focus();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        close_find_btn.connect_clicked(move |_| st.find_revealer.set_reveal_child(false));
    }
    {
        let st = Rc::clone(&state);
        prev_btn.connect_clicked(move |_| st.find_step(false));
    }
    {
        let st = Rc::clone(&state);
        next_btn.connect_clicked(move |_| st.find_step(true));
    }
    {
        let st = Rc::clone(&state);
        find_entry.connect_activate(move |_| st.find_step(true));
    }
    {
        let st = Rc::clone(&state);
        rep_all_btn.connect_clicked(move |_| st.do_replace_all());
    }

    {
        let st = Rc::clone(&state);
        tab_view.connect_selected_page_notify(move |_| st.update_status());
    }
    {
        let st = Rc::clone(&state);
        tab_view.connect_close_page(move |tv, page| {
            let tab = st
                .tabs
                .borrow()
                .iter()
                .find(|t| t.page == *page)
                .cloned();
            if let Some(t) = tab {
                if t.dirty.get() {
                    let dlg = adw::AlertDialog::new(
                        Some("未保存の変更があります"),
                        Some("保存せずにこのタブを閉じますか？"),
                    );
                    dlg.add_response("cancel", "キャンセル");
                    dlg.add_response("discard", "破棄して閉じる");
                    dlg.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
                    dlg.set_default_response(Some("cancel"));
                    let tv_c = tv.clone();
                    let p_c = page.clone();
                    let st_c = Rc::clone(&st);
                    dlg.choose(&st.window, gio::Cancellable::NONE, move |resp| {
                        if resp == "discard" {
                            st_c.tabs.borrow_mut().retain(|x| x.page != p_c);
                            tv_c.close_page_finish(&p_c, true);
                        } else {
                            tv_c.close_page_finish(&p_c, false);
                        }
                    });
                    return glib::Propagation::Stop;
                }
                st.tabs.borrow_mut().retain(|x| x.page != *page);
            }
            glib::Propagation::Proceed
        });
    }

    let key_ctrl = gtk::EventControllerKey::new();
    {
        let st = Rc::clone(&state);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let ctrl = mods.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gtk::gdk::ModifierType::SHIFT_MASK);
            if ctrl {
                match key {
                    gtk::gdk::Key::s | gtk::gdk::Key::S => {
                        if let Some(tab) = st.active_tab() {
                            st.save_tab(&tab, shift);
                        }
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::o => {
                        st.open_dialog();
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::n | gtk::gdk::Key::t => {
                        st.add_tab(None, "");
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::w => {
                        if let Some(p) = st.tab_view.selected_page() {
                            st.tab_view.close_page(&p);
                        }
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::f | gtk::gdk::Key::h => {
                        st.find_revealer.set_reveal_child(true);
                        st.find_entry.grab_focus();
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::plus | gtk::gdk::Key::equal => {
                        st.font_size_pt.set(st.font_size_pt.get() + 1);
                        st.apply_font_size();
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::minus => {
                        st.font_size_pt.set(st.font_size_pt.get() - 1);
                        st.apply_font_size();
                        return glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::_0 => {
                        st.font_size_pt.set(11);
                        st.apply_font_size();
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            } else if key == gtk::gdk::Key::Escape && st.find_revealer.reveals_child() {
                st.find_revealer.set_reveal_child(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    win.add_controller(key_ctrl);

    if initial_files.is_empty() {
        state.add_tab(None, "");
    } else {
        for p in initial_files {
            state.open_path(p.clone());
        }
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
    let (r, c) = replace_all("Alpha alpha", "alpha", "beta", false);
    if r != "beta beta" || c != 2 {
        return Err(format!("replace_all mismatch: {r} ({c})"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut smoke_test = false;
    let mut files = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" => {
                println!("ringo-text-editor {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("ringo-text-editor [--self-check] [--smoke-test] [--version] [FILE...]");
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                return match run_self_check() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("ringo-text-editor self-check failed: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--smoke-test" => smoke_test = true,
            other => {
                if let Some(p) = other.strip_prefix("file://") {
                    files.push(PathBuf::from(p));
                } else {
                    files.push(PathBuf::from(other));
                }
            }
        }
    }

    let flags = gio::ApplicationFlags::NON_UNIQUE;
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();
    app.connect_activate(move |a| build_window(a, &files, smoke_test));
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
