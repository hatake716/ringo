use std::cell::{Cell, RefCell};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use finder_model::{tr, user_dirs, user_trash_files_dir, FileEntry, ViewMode};
use finder_ops::OpProgress;
use gtk::prelude::*;

use crate::artwork::{self, VectorIcon};
use crate::cli::PickerMode;
use crate::glass;
use crate::menus;
use crate::sidebar::{extract_dropped_paths, split_button_layout};

#[derive(Debug, Clone)]
pub struct TabHeaderInfo {
    pub id: u64,
    pub title: String,
    pub location: PathBuf,
    pub active: bool,
}

#[derive(Clone)]
pub struct ChromeCallbacks {
    pub on_back: Rc<dyn Fn()>,
    pub on_forward: Rc<dyn Fn()>,
    pub on_toggle_sidebar: Rc<dyn Fn()>,
    pub on_set_view_mode: Rc<dyn Fn(ViewMode)>,
    pub on_search_changed: Rc<dyn Fn(String, bool)>,
    pub on_search_closed: Rc<dyn Fn()>,
    pub on_search_submit: Rc<dyn Fn()>,
    pub on_switch_tab: Rc<dyn Fn(u64)>,
    pub on_close_tab: Rc<dyn Fn(u64)>,
    pub on_new_tab: Rc<dyn Fn()>,
    pub on_drop_files_to_tab: Rc<dyn Fn(u64, Vec<PathBuf>, bool)>,
    pub on_navigate_crumb: Rc<dyn Fn(PathBuf)>,
    pub on_drop_files_to_dir: Rc<dyn Fn(Vec<PathBuf>, PathBuf, bool)>,
    pub on_empty_trash: Rc<dyn Fn()>,
    pub on_eject_current: Rc<dyn Fn()>,
    pub on_icon_size_changed: Rc<dyn Fn(u32)>,
    pub on_cancel_op: Rc<dyn Fn()>,
    pub on_toggle_terminal: Rc<dyn Fn()>,
    pub on_picker_cancel: Rc<dyn Fn()>,
    pub on_picker_confirm: Rc<dyn Fn(Option<String>)>,
}

pub struct FinderChrome {
    pub toolbar_handle: gtk::WindowHandle,
    pub search_revealer: gtk::Revealer,
    pub tabbar_box: gtk::Box,
    pub trash_banner: gtk::Box,
    pub pathbar_box: gtk::Box,
    pub statusbar_box: gtk::CenterBox,
    pub pickerbar_box: gtk::Box,
    inner: Rc<ChromeInner>,
}

#[derive(Clone)]
struct PathbarSnapshot {
    location: PathBuf,
    selected: Option<FileEntry>,
    selected_tag_hex: Option<String>,
    visible: bool,
}

struct ChromeInner {
    callbacks: ChromeCallbacks,
    picker_mode: PickerMode,
    toolbar_box: gtk::Box,
    fallback_traffic: gtk::Widget,
    right_controls: gtk::WindowControls,
    button_layout: RefCell<String>,
    sidebar_visible: Cell<bool>,
    back_btn: gtk::Button,
    forward_btn: gtk::Button,
    sidebar_btn: gtk::Button,
    title_label: gtk::Label,
    empty_trash_btn: gtk::Button,
    eject_btn: gtk::Button,
    view_icons_btn: gtk::ToggleButton,
    view_list_btn: gtk::ToggleButton,
    view_columns_btn: gtk::ToggleButton,
    view_sync_guard: Cell<bool>,
    action_menu_btn: gtk::MenuButton,
    search_entry: gtk::SearchEntry,
    search_sync_guard: Cell<bool>,
    search_open: Cell<bool>,
    search_contents: Cell<bool>,
    tabbar_box: gtk::Box,
    tabs_flow: gtk::Box,
    trash_banner: gtk::Box,
    pathbar_box: gtk::Box,
    crumbs_flow: gtk::Box,
    last_pathbar: RefCell<Option<PathbarSnapshot>>,
    statusbar_box: gtk::CenterBox,
    status_label: gtk::Label,
    terminal_btn: gtk::ToggleButton,
    terminal_icon_box: gtk::Box,
    terminal_sync_guard: Cell<bool>,
    last_statusbar_pref: Cell<bool>,
    op_box: gtk::Box,
    op_label: gtk::Label,
    op_progress: gtk::ProgressBar,
    icon_size_scale: gtk::Scale,
    icon_size_sync_guard: Cell<bool>,
    picker_filename_entry: Option<gtk::Entry>,
    picker_confirm_btn: gtk::Button,
    _theme_handles: RefCell<Vec<gio::Settings>>,
}

fn crumb_display_name(path: &Path) -> String {
    if path == Path::new("/") {
        return tr("Computer").into_owned();
    }
    if path == user_trash_files_dir() {
        return tr("Trash").into_owned();
    }
    if path == user_dirs().home {
        return tr("Home").into_owned();
    }
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

fn ancestor_chain(path: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut acc = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                acc.push("/");
                chain.push(acc.clone());
            }
            Component::Normal(part) => {
                acc.push(part);
                chain.push(acc.clone());
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {}
        }
    }
    if chain.is_empty() {
        chain.push(path.to_path_buf());
    }
    chain
}

fn pathbar_dir_chain(location: &Path, home: &Path, trash_dir: &Path) -> Vec<PathBuf> {
    if location.starts_with(trash_dir) {
        let mut chain = vec![trash_dir.to_path_buf()];
        if let Ok(rel) = location.strip_prefix(trash_dir) {
            let mut acc = trash_dir.to_path_buf();
            for comp in rel.components() {
                if let Component::Normal(part) = comp {
                    acc.push(part);
                    chain.push(acc.clone());
                }
            }
        }
        return chain;
    }

    if !home.as_os_str().is_empty() && location.starts_with(home) {
        let mut chain = vec![home.to_path_buf()];
        if let Ok(rel) = location.strip_prefix(home) {
            let mut acc = home.to_path_buf();
            for comp in rel.components() {
                if let Component::Normal(part) = comp {
                    acc.push(part);
                    chain.push(acc.clone());
                }
            }
        }
        return chain;
    }

    ancestor_chain(location)
}

fn build_toolbar_action_menu() -> gio::Menu {
    let menu = gio::Menu::new();

    let s1 = gio::Menu::new();
    s1.append(Some(&tr("New Tab")), Some("win.new-tab"));
    s1.append(Some(&tr("Close Tab")), Some("win.close-tab"));
    s1.append(Some(&tr("Show Tab Bar")), Some("win.toggle-tabbar"));
    menu.append_section(None, &s1);

    let s2 = gio::Menu::new();
    s2.append(Some(&tr("New Folder")), Some("win.new-folder"));
    s2.append(Some(&tr("Go to Folder…")), Some("win.go-to-folder"));
    s2.append(Some(&tr("Settings…")), Some("win.preferences"));
    s2.append(Some(&tr("Get Info")), Some("win.get-info"));
    s2.append(Some(&tr("Open in Terminal")), Some("win.open-in-terminal"));
    menu.append_section(None, &s2);

    let s3 = gio::Menu::new();
    s3.append(Some(&tr("Undo")), Some("win.undo"));
    s3.append(Some(&tr("Redo")), Some("win.redo"));
    menu.append_section(None, &s3);

    let s4 = gio::Menu::new();
    let sort_label = tr("Sort By: ");
    let sort_title = sort_label.trim_end_matches([':', '：', ' ']);
    s4.append_submenu(Some(sort_title), &menus::build_sort_menu());
    s4.append(Some(&tr("View Options…")), Some("win.view-options"));
    s4.append(Some(&tr("Show Preview Pane")), Some("win.toggle-preview"));
    s4.append(Some(&tr("Show Sidebar")), Some("win.toggle-sidebar"));
    s4.append(Some(&tr("Show Terminal")), Some("win.toggle-terminal"));
    s4.append(Some(&tr("Show Hidden Files")), Some("win.toggle-hidden"));
    menu.append_section(None, &s4);

    menu
}

fn attach_dir_drop_target(
    widget: &impl IsA<gtk::Widget>,
    dest_dir: PathBuf,
    on_drop: Rc<dyn Fn(Vec<PathBuf>, PathBuf, bool)>,
) {
    let drop = gtk::DropTarget::new(
        glib::Type::INVALID,
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    drop.set_types(&[
        gdk::FileList::static_type(),
        gio::File::static_type(),
        glib::Type::STRING,
    ]);

    let pick_action = |target: &gtk::DropTarget| -> gdk::DragAction {
        let actions = target
            .current_drop()
            .map(|d| d.actions())
            .unwrap_or(gdk::DragAction::MOVE);
        if actions == gdk::DragAction::COPY {
            gdk::DragAction::COPY
        } else {
            gdk::DragAction::MOVE
        }
    };

    let w_enter = widget.as_ref().downgrade();
    drop.connect_enter(move |target, _, _| {
        if let Some(w) = w_enter.upgrade() {
            w.add_css_class("drop-target-active");
        }
        pick_action(target)
    });

    let w_motion = widget.as_ref().downgrade();
    drop.connect_motion(move |target, _, _| {
        if let Some(w) = w_motion.upgrade() {
            w.add_css_class("drop-target-active");
        }
        pick_action(target)
    });

    let w_leave = widget.as_ref().downgrade();
    drop.connect_leave(move |_| {
        if let Some(w) = w_leave.upgrade() {
            w.remove_css_class("drop-target-active");
        }
    });

    let w_drop = widget.as_ref().downgrade();
    drop.connect_drop(move |target, value, _, _| {
        if let Some(w) = w_drop.upgrade() {
            w.remove_css_class("drop-target-active");
        }
        let paths = extract_dropped_paths(value);
        if paths.is_empty() {
            return false;
        }
        let copy = target
            .current_drop()
            .map(|d| d.actions() == gdk::DragAction::COPY)
            .unwrap_or(false);
        on_drop(paths, dest_dir.clone(), copy);
        true
    });

    widget.add_controller(drop);
}

fn attach_tab_spring_drop(
    pill: &gtk::Box,
    tab_id: u64,
    is_active: bool,
    on_switch_tab: Rc<dyn Fn(u64)>,
    on_drop_to_tab: Rc<dyn Fn(u64, Vec<PathBuf>, bool)>,
) {
    let drop = gtk::DropTarget::new(
        glib::Type::INVALID,
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    drop.set_types(&[
        gdk::FileList::static_type(),
        gio::File::static_type(),
        glib::Type::STRING,
    ]);

    let timer_slot: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));

    let pick_action = |target: &gtk::DropTarget| -> gdk::DragAction {
        let actions = target
            .current_drop()
            .map(|d| d.actions())
            .unwrap_or(gdk::DragAction::MOVE);
        if actions == gdk::DragAction::COPY {
            gdk::DragAction::COPY
        } else {
            gdk::DragAction::MOVE
        }
    };

    let pill_enter = pill.downgrade();
    let timer_enter = Rc::clone(&timer_slot);
    let switch_cb = Rc::clone(&on_switch_tab);
    drop.connect_enter(move |target, _, _| {
        if let Some(w) = pill_enter.upgrade() {
            w.add_css_class("drop-target-active");
        }
        if !is_active {
            if let Some(prev) = timer_enter.borrow_mut().take() {
                prev.remove();
            }
            let timer_clear = Rc::clone(&timer_enter);
            let switch_fire = Rc::clone(&switch_cb);
            let src_id = glib::timeout_add_local_once(Duration::from_millis(450), move || {
                *timer_clear.borrow_mut() = None;
                switch_fire(tab_id);
            });
            *timer_enter.borrow_mut() = Some(src_id);
        }
        pick_action(target)
    });

    let pill_motion = pill.downgrade();
    drop.connect_motion(move |target, _, _| {
        if let Some(w) = pill_motion.upgrade() {
            w.add_css_class("drop-target-active");
        }
        pick_action(target)
    });

    let pill_leave = pill.downgrade();
    let timer_leave = Rc::clone(&timer_slot);
    drop.connect_leave(move |_| {
        if let Some(w) = pill_leave.upgrade() {
            w.remove_css_class("drop-target-active");
        }
        if let Some(prev) = timer_leave.borrow_mut().take() {
            prev.remove();
        }
    });

    let pill_drop = pill.downgrade();
    let timer_drop = Rc::clone(&timer_slot);
    drop.connect_drop(move |target, value, _, _| {
        if let Some(w) = pill_drop.upgrade() {
            w.remove_css_class("drop-target-active");
        }
        if let Some(prev) = timer_drop.borrow_mut().take() {
            prev.remove();
        }
        let paths = extract_dropped_paths(value);
        if paths.is_empty() {
            return false;
        }
        let copy = target
            .current_drop()
            .map(|d| d.actions() == gdk::DragAction::COPY)
            .unwrap_or(false);
        on_drop_to_tab(tab_id, paths, copy);
        true
    });

    pill.add_controller(drop);
}

impl FinderChrome {
    pub fn new(
        window: &gtk::Window,
        picker_mode: PickerMode,
        initial_filename: Option<&str>,
        accept_label: Option<&str>,
        callbacks: ChromeCallbacks,
    ) -> Self {
        let theme = glass::read_theme_state();

        // Unified 52px Toolbar inside WindowHandle
        let toolbar_handle = gtk::WindowHandle::new();
        let toolbar_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        toolbar_box.add_css_class("finder-toolbar");

        let fallback_traffic = artwork::build_traffic_lights(window);
        fallback_traffic.set_visible(false);
        let right_controls = gtk::WindowControls::new(gtk::PackType::End);

        let sidebar_btn = gtk::Button::new();
        sidebar_btn.add_css_class("finder-capsule-btn");
        sidebar_btn.set_valign(gtk::Align::Center);
        sidebar_btn.set_tooltip_text(Some(&tr("Show Sidebar")));
        sidebar_btn.set_visible(false);

        // Connected [< | >] navigation capsule (27 + 1 + 27 + borders)
        let nav_capsule = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        nav_capsule.add_css_class("finder-nav-capsule");
        nav_capsule.set_size_request(-1, 26);
        nav_capsule.set_halign(gtk::Align::Center);
        nav_capsule.set_valign(gtk::Align::Center);

        let back_btn = gtk::Button::new();
        back_btn.add_css_class("finder-nav-btn");
        back_btn.add_css_class("finder-nav-left");
        back_btn.set_size_request(27, 24);
        back_btn.set_tooltip_text(Some(&tr("Back (Alt+Left)")));
        back_btn.set_sensitive(false);
        back_btn.set_opacity(0.35);

        let nav_sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
        nav_sep.add_css_class("finder-nav-sep");

        let forward_btn = gtk::Button::new();
        forward_btn.add_css_class("finder-nav-btn");
        forward_btn.add_css_class("finder-nav-right");
        forward_btn.set_size_request(27, 24);
        forward_btn.set_tooltip_text(Some(&tr("Forward (Alt+Right)")));
        forward_btn.set_sensitive(false);
        forward_btn.set_opacity(0.35);

        nav_capsule.append(&back_btn);
        nav_capsule.append(&nav_sep);
        nav_capsule.append(&forward_btn);

        let title_label = gtk::Label::new(Some(&tr("Files(RS)")));
        title_label.add_css_class("finder-toolbar-title");
        title_label.set_ellipsize(pango::EllipsizeMode::Middle);
        title_label.set_xalign(0.0);
        title_label.set_valign(gtk::Align::Center);

        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);

        // Contextual Trash Empty pill
        let empty_trash_btn = gtk::Button::with_label(&tr("Empty"));
        empty_trash_btn.add_css_class("finder-capsule-btn");
        empty_trash_btn.set_valign(gtk::Align::Center);
        empty_trash_btn.set_tooltip_text(Some(&tr("Empty Trash (Ctrl+Shift+Delete)")));
        empty_trash_btn.set_visible(false);

        // Contextual Eject pill
        let eject_btn = gtk::Button::new();
        eject_btn.add_css_class("finder-capsule-btn");
        eject_btn.set_valign(gtk::Align::Center);
        eject_btn.set_tooltip_text(Some(&tr("Eject device (Ctrl+E)")));
        eject_btn.set_visible(false);

        // 3-segment View Switcher pill
        let seg_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        seg_box.add_css_class("finder-segmented");
        seg_box.set_halign(gtk::Align::Center);
        seg_box.set_valign(gtk::Align::Center);
        seg_box.set_tooltip_text(Some(&tr("View (Ctrl+1, Ctrl+2, Ctrl+3)")));

        let view_icons_btn = gtk::ToggleButton::new();
        view_icons_btn.add_css_class("finder-seg-btn");
        view_icons_btn.set_tooltip_text(Some(&tr("Icons")));
        view_icons_btn.set_active(true);

        let view_list_btn = gtk::ToggleButton::new();
        view_list_btn.add_css_class("finder-seg-btn");
        view_list_btn.set_tooltip_text(Some(&tr("List")));
        view_list_btn.set_group(Some(&view_icons_btn));

        let view_columns_btn = gtk::ToggleButton::new();
        view_columns_btn.add_css_class("finder-seg-btn");
        view_columns_btn.set_tooltip_text(Some(&tr("Columns")));
        view_columns_btn.set_group(Some(&view_icons_btn));

        seg_box.append(&view_icons_btn);
        seg_box.append(&view_list_btn);
        seg_box.append(&view_columns_btn);

        // Action Menu capsule [(...) v]
        let action_menu_btn = gtk::MenuButton::new();
        action_menu_btn.add_css_class("finder-capsule-btn");
        action_menu_btn.set_valign(gtk::Align::Center);
        action_menu_btn.set_tooltip_text(Some(&tr("Actions")));
        action_menu_btn.set_menu_model(Some(&build_toolbar_action_menu()));

        // Always-visible 170px inline search field
        let search_entry = gtk::SearchEntry::new();
        search_entry.add_css_class("finder-search-entry");
        search_entry.set_width_request(170);
        search_entry.set_valign(gtk::Align::Center);
        search_entry.set_placeholder_text(Some(&tr("Search")));

        toolbar_box.append(&fallback_traffic);
        toolbar_box.append(&sidebar_btn);
        toolbar_box.append(&nav_capsule);
        toolbar_box.append(&title_label);
        toolbar_box.append(&spacer);
        toolbar_box.append(&empty_trash_btn);
        toolbar_box.append(&eject_btn);
        toolbar_box.append(&seg_box);
        toolbar_box.append(&action_menu_btn);
        toolbar_box.append(&search_entry);
        toolbar_box.append(&right_controls);
        toolbar_handle.set_child(Some(&toolbar_box));

        // Kept hidden for API compatibility without extra toolbar height
        let search_revealer = gtk::Revealer::new();
        search_revealer.set_reveal_child(false);
        search_revealer.set_visible(false);

        let trash_banner = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        trash_banner.set_visible(false);

        // Multi-tab bar
        let tabbar_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tabbar_box.add_css_class("finder-tabbar");
        tabbar_box.set_visible(false);

        let tabs_scroll = gtk::ScrolledWindow::new();
        tabs_scroll.set_hexpand(true);
        tabs_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        let tabs_flow = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tabs_scroll.set_child(Some(&tabs_flow));

        let new_tab_btn = gtk::Button::from_icon_name("list-add-symbolic");
        new_tab_btn.add_css_class("flat");
        new_tab_btn.set_tooltip_text(Some(&tr("New Tab")));

        tabbar_box.append(&tabs_scroll);
        tabbar_box.append(&new_tab_btn);

        // Flat Pathbar (28px)
        let pathbar_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        pathbar_box.add_css_class("finder-pathbar");

        let crumbs_scroll = gtk::ScrolledWindow::new();
        crumbs_scroll.set_hexpand(true);
        crumbs_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        let crumbs_flow = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        crumbs_flow.set_valign(gtk::Align::Center);
        crumbs_scroll.set_child(Some(&crumbs_flow));
        pathbar_box.append(&crumbs_scroll);

        // Centered Statusbar (26px)
        let statusbar_box = gtk::CenterBox::new();
        statusbar_box.add_css_class("finder-statusbar");

        let op_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        op_box.set_valign(gtk::Align::Center);
        op_box.set_visible(false);
        let op_label = gtk::Label::new(None);
        op_label.add_css_class("finder-muted");
        op_label.set_ellipsize(pango::EllipsizeMode::Middle);
        op_label.set_max_width_chars(24);
        let op_progress = gtk::ProgressBar::new();
        op_progress.set_valign(gtk::Align::Center);
        op_progress.set_width_request(110);
        let op_cancel_btn = gtk::Button::from_icon_name("process-stop-symbolic");
        op_cancel_btn.add_css_class("flat");
        op_cancel_btn.add_css_class("circular");
        op_cancel_btn.set_tooltip_text(Some(&tr("Cancel")));
        op_box.append(&op_label);
        op_box.append(&op_progress);
        op_box.append(&op_cancel_btn);

        let status_label = gtk::Label::new(None);
        status_label.set_halign(gtk::Align::Center);
        status_label.set_valign(gtk::Align::Center);
        status_label.set_ellipsize(pango::EllipsizeMode::End);

        let icon_size_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 32.0, 128.0, 4.0);
        icon_size_scale.add_css_class("finder-icon-slider");
        icon_size_scale.set_width_request(110);
        icon_size_scale.set_draw_value(false);
        icon_size_scale.set_valign(gtk::Align::Center);
        icon_size_scale.set_tooltip_text(Some(&tr("Icon size (Ctrl+scroll)")));
        icon_size_scale.set_value(64.0);
        icon_size_scale.set_visible(false);

        let start_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        start_box.set_valign(gtk::Align::Center);

        let terminal_btn = gtk::ToggleButton::new();
        terminal_btn.add_css_class("finder-terminal-toggle");
        terminal_btn.set_valign(gtk::Align::Center);
        terminal_btn.set_tooltip_text(Some(&tr("Toggle Terminal (Ctrl+`)")));
        terminal_btn.set_visible(picker_mode == PickerMode::None);
        let term_btn_content = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        term_btn_content.set_valign(gtk::Align::Center);
        let terminal_icon_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        terminal_icon_box.set_valign(gtk::Align::Center);
        let term_lbl = gtk::Label::new(Some(&tr("Terminal")));
        term_btn_content.append(&terminal_icon_box);
        term_btn_content.append(&term_lbl);
        terminal_btn.set_child(Some(&term_btn_content));

        start_box.append(&terminal_btn);
        start_box.append(&op_box);

        statusbar_box.set_start_widget(Some(&start_box));
        statusbar_box.set_center_widget(Some(&status_label));
        statusbar_box.set_end_widget(Some(&icon_size_scale));

        // File Picker Bar
        let pickerbar_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        pickerbar_box.add_css_class("finder-pickerbar");
        pickerbar_box.set_visible(picker_mode != PickerMode::None);

        let picker_filename_entry = if picker_mode == PickerMode::SaveFile {
            let lbl = gtk::Label::new(Some(&tr("File name:")));
            let entry = gtk::Entry::new();
            entry.set_hexpand(true);
            if let Some(name) = initial_filename {
                entry.set_text(name);
            }
            pickerbar_box.append(&lbl);
            pickerbar_box.append(&entry);
            Some(entry)
        } else {
            let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            pickerbar_box.append(&spacer);
            None
        };

        let picker_cancel_btn = gtk::Button::with_label(&tr("Cancel"));
        let confirm_label = accept_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| match picker_mode {
                PickerMode::SaveFile => tr("Save").into_owned(),
                PickerMode::ChooseFolder | PickerMode::ChooseFolders => tr("Choose").into_owned(),
                _ => tr("Open").into_owned(),
            });
        let picker_confirm_btn = gtk::Button::with_label(&confirm_label);
        picker_confirm_btn.add_css_class("suggested-action");
        pickerbar_box.append(&picker_cancel_btn);
        pickerbar_box.append(&picker_confirm_btn);

        let inner = Rc::new(ChromeInner {
            callbacks,
            picker_mode,
            toolbar_box: toolbar_box.clone(),
            fallback_traffic,
            right_controls,
            button_layout: RefCell::new(theme.button_layout.clone()),
            sidebar_visible: Cell::new(true),
            back_btn: back_btn.clone(),
            forward_btn: forward_btn.clone(),
            sidebar_btn: sidebar_btn.clone(),
            title_label,
            empty_trash_btn: empty_trash_btn.clone(),
            eject_btn: eject_btn.clone(),
            view_icons_btn: view_icons_btn.clone(),
            view_list_btn: view_list_btn.clone(),
            view_columns_btn: view_columns_btn.clone(),
            view_sync_guard: Cell::new(false),
            action_menu_btn: action_menu_btn.clone(),
            search_entry: search_entry.clone(),
            search_sync_guard: Cell::new(false),
            search_open: Cell::new(false),
            search_contents: Cell::new(false),
            tabbar_box: tabbar_box.clone(),
            tabs_flow,
            trash_banner: trash_banner.clone(),
            pathbar_box: pathbar_box.clone(),
            crumbs_flow,
            last_pathbar: RefCell::new(None),
            statusbar_box: statusbar_box.clone(),
            status_label,
            terminal_btn: terminal_btn.clone(),
            terminal_icon_box,
            terminal_sync_guard: Cell::new(false),
            last_statusbar_pref: Cell::new(true),
            op_box,
            op_label,
            op_progress,
            icon_size_scale: icon_size_scale.clone(),
            icon_size_sync_guard: Cell::new(false),
            picker_filename_entry: picker_filename_entry.clone(),
            picker_confirm_btn: picker_confirm_btn.clone(),
            _theme_handles: RefCell::new(Vec::new()),
        });

        inner.apply_button_layout(&theme.button_layout);
        inner.refresh_chrome_icons();

        // Refresh crisp vector icons on theme or DPI scale changes
        {
            let iw = Rc::downgrade(&inner);
            let handles = glass::connect_theme_changed(move || {
                if let Some(i) = iw.upgrade() {
                    i.refresh_chrome_icons();
                    i.rerender_last_pathbar();
                }
            });
            *inner._theme_handles.borrow_mut() = handles;
        }
        {
            let iw = Rc::downgrade(&inner);
            toolbar_box.connect_scale_factor_notify(move |_| {
                if let Some(i) = iw.upgrade() {
                    i.refresh_chrome_icons();
                    i.rerender_last_pathbar();
                }
            });
        }

        // Wire signals
        {
            let iw = Rc::downgrade(&inner);
            back_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_back)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            forward_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_forward)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            sidebar_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_toggle_sidebar)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            new_tab_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_new_tab)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            empty_trash_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_empty_trash)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            eject_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_eject_current)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            op_cancel_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_cancel_op)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            terminal_btn.connect_toggled(move |_| {
                if let Some(i) = iw.upgrade() {
                    if !i.terminal_sync_guard.get() {
                        (i.callbacks.on_toggle_terminal)();
                    }
                }
            });
        }

        // Segmented view buttons
        for (btn, mode) in [
            (&view_icons_btn, ViewMode::Icons),
            (&view_list_btn, ViewMode::List),
            (&view_columns_btn, ViewMode::Columns),
        ] {
            let iw = Rc::downgrade(&inner);
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                if let Some(i) = iw.upgrade() {
                    if !i.view_sync_guard.get() {
                        (i.callbacks.on_set_view_mode)(mode);
                    }
                }
            });
        }

        // Icon size slider
        {
            let iw = Rc::downgrade(&inner);
            icon_size_scale.connect_value_changed(move |s| {
                if let Some(i) = iw.upgrade() {
                    if !i.icon_size_sync_guard.get() {
                        (i.callbacks.on_icon_size_changed)(s.value().round() as u32);
                    }
                }
            });
        }

        // Inline search entry
        {
            let iw = Rc::downgrade(&inner);
            search_entry.connect_search_changed(move |e| {
                let Some(i) = iw.upgrade() else {
                    return;
                };
                if i.search_sync_guard.get() {
                    return;
                }
                let q = e.text().to_string();
                i.search_open.set(!q.trim().is_empty());
                (i.callbacks.on_search_changed)(q, i.search_contents.get());
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            search_entry.connect_activate(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_search_submit)();
                }
            });
        }
        {
            let key_ctrl = gtk::EventControllerKey::new();
            let iw = Rc::downgrade(&inner);
            key_ctrl.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let Some(i) = iw.upgrade() {
                        i.close_search();
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
            search_entry.add_controller(key_ctrl);
        }

        // Picker buttons
        {
            let iw = Rc::downgrade(&inner);
            picker_cancel_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_picker_cancel)();
                }
            });
        }
        {
            let iw = Rc::downgrade(&inner);
            picker_confirm_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    let name = i
                        .picker_filename_entry
                        .as_ref()
                        .map(|e| e.text().to_string());
                    (i.callbacks.on_picker_confirm)(name);
                }
            });
        }
        if let Some(ref entry) = picker_filename_entry {
            let iw = Rc::downgrade(&inner);
            entry.connect_activate(move |e| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_picker_confirm)(Some(e.text().to_string()));
                }
            });
        }

        Self {
            toolbar_handle,
            search_revealer,
            tabbar_box,
            trash_banner,
            pathbar_box,
            statusbar_box,
            pickerbar_box,
            inner,
        }
    }

    pub fn set_title(&self, title: &str) {
        self.inner.title_label.set_text(title);
    }

    pub fn set_nav_sensitivity(&self, can_back: bool, can_forward: bool) {
        self.inner.back_btn.set_sensitive(can_back);
        self.inner
            .back_btn
            .set_opacity(if can_back { 1.0 } else { 0.35 });
        self.inner.forward_btn.set_sensitive(can_forward);
        self.inner
            .forward_btn
            .set_opacity(if can_forward { 1.0 } else { 0.35 });
    }

    pub fn set_view_mode(&self, mode: ViewMode) {
        self.inner.view_sync_guard.set(true);
        match mode {
            ViewMode::Icons => self.inner.view_icons_btn.set_active(true),
            ViewMode::List => self.inner.view_list_btn.set_active(true),
            ViewMode::Columns => self.inner.view_columns_btn.set_active(true),
        }
        self.inner.view_sync_guard.set(false);
        self.inner
            .icon_size_scale
            .set_visible(mode == ViewMode::Icons);
    }

    pub fn set_icon_size(&self, px: u32) {
        self.inner.icon_size_sync_guard.set(true);
        self.inner
            .icon_size_scale
            .set_value((px.clamp(32, 128)) as f64);
        self.inner.icon_size_sync_guard.set(false);
    }

    pub fn set_sidebar_visible(&self, visible: bool) {
        self.inner.sidebar_visible.set(visible);
        self.inner.sidebar_btn.set_visible(!visible);
        let tip = if visible {
            tr("Hide Sidebar")
        } else {
            tr("Show Sidebar")
        };
        self.inner.sidebar_btn.set_tooltip_text(Some(&tip));
        let layout = self.inner.button_layout.borrow().clone();
        self.inner.apply_button_layout(&layout);
    }

    pub fn update_button_layout(&self, layout: &str) {
        *self.inner.button_layout.borrow_mut() = layout.to_string();
        self.inner.apply_button_layout(layout);
    }

    pub fn set_search_open(&self, open: bool, focus_entry: bool) {
        self.inner.search_sync_guard.set(true);
        self.inner.search_open.set(open);
        if !open {
            self.inner.search_entry.set_text("");
        }
        self.inner.search_sync_guard.set(false);
        if open && focus_entry {
            self.inner.search_entry.grab_focus();
            self.inner.search_entry.select_region(0, -1);
        }
    }

    pub fn set_search_state(&self, open: bool, query: &str, contents: bool) {
        self.inner.search_sync_guard.set(true);
        self.inner.search_open.set(open);
        self.inner.search_contents.set(contents);
        if self.inner.search_entry.text().as_str() != query {
            self.inner.search_entry.set_text(query);
        }
        self.inner.search_sync_guard.set(false);
    }

    pub fn is_search_open(&self) -> bool {
        self.inner.search_open.get()
            || !self.inner.search_entry.text().trim().is_empty()
            || self.inner.search_entry.has_focus()
    }

    pub fn set_tabs(&self, tabs: &[TabHeaderInfo], force_show_tabbar: bool) {
        while let Some(child) = self.inner.tabs_flow.first_child() {
            self.inner.tabs_flow.remove(&child);
        }

        let show_bar = tabs.len() > 1 || force_show_tabbar;
        self.inner.tabbar_box.set_visible(show_bar);

        let multi = tabs.len() > 1;
        for tab in tabs {
            let pill = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            pill.add_css_class("finder-tab");
            if tab.active {
                pill.add_css_class("finder-tab-active");
            }

            let title_btn = gtk::Button::with_label(&tab.title);
            title_btn.add_css_class("flat");
            if let Some(lbl) = title_btn
                .child()
                .and_then(|c| c.downcast::<gtk::Label>().ok())
            {
                lbl.set_ellipsize(pango::EllipsizeMode::End);
                lbl.set_max_width_chars(22);
            }
            let tab_id = tab.id;
            let iw = Rc::downgrade(&self.inner);
            title_btn.connect_clicked(move |_| {
                if let Some(i) = iw.upgrade() {
                    (i.callbacks.on_switch_tab)(tab_id);
                }
            });
            pill.append(&title_btn);

            if multi {
                let close_btn = gtk::Button::from_icon_name("window-close-symbolic");
                close_btn.add_css_class("flat");
                close_btn.add_css_class("circular");
                close_btn.set_valign(gtk::Align::Center);
                close_btn.set_tooltip_text(Some(&tr("Close Tab")));
                let iw_close = Rc::downgrade(&self.inner);
                close_btn.connect_clicked(move |_| {
                    if let Some(i) = iw_close.upgrade() {
                        (i.callbacks.on_close_tab)(tab_id);
                    }
                });
                pill.append(&close_btn);

                // Middle-click to close tab
                let mid_click = gtk::GestureClick::new();
                mid_click.set_button(2);
                let iw_mid = Rc::downgrade(&self.inner);
                mid_click.connect_pressed(move |_, _, _, _| {
                    if let Some(i) = iw_mid.upgrade() {
                        (i.callbacks.on_close_tab)(tab_id);
                    }
                });
                pill.add_controller(mid_click);
            }

            // 450ms spring-loaded drag-hover switching + direct drop onto tab
            attach_tab_spring_drop(
                &pill,
                tab.id,
                tab.active,
                Rc::clone(&self.inner.callbacks.on_switch_tab),
                Rc::clone(&self.inner.callbacks.on_drop_files_to_tab),
            );

            self.inner.tabs_flow.append(&pill);
        }
    }

    pub fn set_trash_state(&self, in_trash: bool, has_items: bool) {
        self.inner.trash_banner.set_visible(false);
        self.inner.empty_trash_btn.set_visible(in_trash);
        self.inner.empty_trash_btn.set_sensitive(has_items);
    }

    pub fn set_eject_visible(&self, visible: bool, device_name: Option<&str>) {
        self.inner.eject_btn.set_visible(visible);
        if let Some(name) = device_name {
            self.inner
                .eject_btn
                .set_tooltip_text(Some(&format!("{}“{name}”", tr("Eject "))));
        } else {
            self.inner
                .eject_btn
                .set_tooltip_text(Some(&tr("Eject device (Ctrl+E)")));
        }
    }

    pub fn set_pathbar(
        &self,
        location: &Path,
        selected_entry: Option<&FileEntry>,
        selected_tag_hex: Option<&str>,
        visible: bool,
    ) {
        let snapshot = PathbarSnapshot {
            location: location.to_path_buf(),
            selected: selected_entry.cloned(),
            selected_tag_hex: selected_tag_hex.map(ToOwned::to_owned),
            visible,
        };
        *self.inner.last_pathbar.borrow_mut() = Some(snapshot.clone());
        self.inner.render_pathbar(&snapshot);
    }

    pub fn set_terminal_active(&self, active: bool) {
        self.inner.terminal_sync_guard.set(true);
        self.inner.terminal_btn.set_active(active);
        self.inner.terminal_sync_guard.set(false);
    }

    pub fn set_statusbar_text(&self, text: &str, statusbar_pref: bool) {
        self.inner.last_statusbar_pref.set(statusbar_pref);
        self.inner.status_label.set_text(text);
        let op_active = self.inner.op_box.is_visible();
        self.inner
            .status_label
            .set_visible(statusbar_pref && !op_active);
        let keep_for_terminal = self.inner.picker_mode == PickerMode::None;
        self.inner
            .statusbar_box
            .set_visible(statusbar_pref || op_active || keep_for_terminal);
    }

    pub fn set_op_progress(&self, progress: Option<&OpProgress>, statusbar_pref: bool) {
        self.inner.last_statusbar_pref.set(statusbar_pref);
        let keep_for_terminal = self.inner.picker_mode == PickerMode::None;
        match progress {
            Some(p) => {
                let label = if p.total_files > 0 {
                    format!(
                        "{} ({}/{})",
                        p.current_item,
                        p.completed_files.min(p.total_files),
                        p.total_files
                    )
                } else {
                    p.current_item.clone()
                };
                self.inner.op_label.set_text(&label);
                if p.total_bytes > 0 {
                    let frac = (p.completed_bytes as f64 / p.total_bytes as f64).clamp(0.0, 1.0);
                    self.inner.op_progress.set_fraction(frac);
                } else {
                    self.inner.op_progress.pulse();
                }
                self.inner.op_box.set_visible(true);
                self.inner.status_label.set_visible(false);
                self.inner.statusbar_box.set_visible(true);
            }
            None => {
                self.inner.op_box.set_visible(false);
                self.inner.status_label.set_visible(statusbar_pref);
                self.inner
                    .statusbar_box
                    .set_visible(statusbar_pref || keep_for_terminal);
            }
        }
    }

    pub fn set_picker_confirm_sensitive(&self, sensitive: bool) {
        if self.inner.picker_mode != PickerMode::None {
            self.inner.picker_confirm_btn.set_sensitive(sensitive);
        }
    }

    pub fn picker_filename(&self) -> Option<String> {
        self.inner
            .picker_filename_entry
            .as_ref()
            .map(|e| e.text().to_string())
    }
}

impl ChromeInner {
    fn refresh_chrome_icons(&self) {
        let dark = glass::read_theme_state().dark;
        let scale = self.toolbar_box.scale_factor().max(1);
        let ink = glass::ink_color(dark);
        let muted = glass::muted_color(dark);

        self.sidebar_btn.set_child(Some(&glass::vector_icon_picture(
            VectorIcon::Sidebar,
            ink,
            15,
            scale,
        )));
        self.back_btn.set_child(Some(&glass::vector_icon_picture(
            VectorIcon::ChevronLeft,
            ink,
            13,
            scale,
        )));
        self.forward_btn.set_child(Some(&glass::vector_icon_picture(
            VectorIcon::ChevronRight,
            ink,
            13,
            scale,
        )));

        let eject_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        eject_box.set_valign(gtk::Align::Center);
        eject_box.append(&glass::vector_icon_picture(
            VectorIcon::Eject,
            ink,
            12,
            scale,
        ));
        eject_box.append(&gtk::Label::new(Some(&tr("Eject"))));
        self.eject_btn.set_child(Some(&eject_box));

        self.view_icons_btn.set_child(Some(&glass::vector_icon_picture(
            VectorIcon::Grid,
            ink,
            14,
            scale,
        )));
        self.view_list_btn.set_child(Some(&glass::vector_icon_picture(
            VectorIcon::List,
            ink,
            14,
            scale,
        )));
        self.view_columns_btn
            .set_child(Some(&glass::vector_icon_picture(
                VectorIcon::Columns,
                ink,
                14,
                scale,
            )));

        let action_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        action_box.set_valign(gtk::Align::Center);
        action_box.append(&glass::vector_icon_picture(
            VectorIcon::Ellipsis,
            ink,
            14,
            scale,
        ));
        action_box.append(&glass::vector_icon_picture(
            VectorIcon::ChevronDown,
            muted,
            9,
            scale,
        ));
        self.action_menu_btn.set_child(Some(&action_box));

        while let Some(c) = self.terminal_icon_box.first_child() {
            self.terminal_icon_box.remove(&c);
        }
        self.terminal_icon_box.append(&glass::vector_icon_picture(
            VectorIcon::Terminal,
            ink,
            13,
            scale,
        ));
    }

    fn rerender_last_pathbar(&self) {
        if let Some(ref snap) = *self.last_pathbar.borrow() {
            self.render_pathbar(snap);
        }
    }

    fn render_pathbar(&self, snap: &PathbarSnapshot) {
        self.pathbar_box.set_visible(snap.visible);
        while let Some(child) = self.crumbs_flow.first_child() {
            self.crumbs_flow.remove(&child);
        }
        if !snap.visible {
            return;
        }

        let dark = glass::read_theme_state().dark;
        let scale = self.pathbar_box.scale_factor().max(1);
        let muted = glass::muted_color(dark);
        let tertiary = glass::tertiary_color(dark);
        let home = user_dirs().home;
        let trash_dir = user_trash_files_dir();

        enum CrumbKind {
            VectorPlace(VectorIcon),
            Folder(PathBuf),
            SelectedEntry(FileEntry, Option<String>),
            Ellipsis,
        }

        struct CrumbItem {
            label: String,
            target: Option<PathBuf>,
            kind: CrumbKind,
            drop_dir: Option<PathBuf>,
        }

        let mut items: Vec<CrumbItem> = Vec::new();
        let raw = snap.location.to_string_lossy();

        if raw == "recents:" {
            items.push(CrumbItem {
                label: tr("Recents").into_owned(),
                target: Some(PathBuf::from("recents:")),
                kind: CrumbKind::VectorPlace(VectorIcon::Clock),
                drop_dir: None,
            });
        } else if let Some(tag_name) = raw.strip_prefix("tag:") {
            items.push(CrumbItem {
                label: format!("{}{}", tr("Tag: "), tr(tag_name)),
                target: Some(snap.location.clone()),
                kind: CrumbKind::VectorPlace(VectorIcon::Tag),
                drop_dir: None,
            });
        } else {
            let chain = pathbar_dir_chain(&snap.location, &home, &trash_dir);
            let total = chain.len();
            let indices: Vec<Option<usize>> = if total > 6 {
                let mut v = vec![Some(0), None];
                for idx in (total - 4)..total {
                    v.push(Some(idx));
                }
                v
            } else {
                (0..total).map(Some).collect()
            };

            for entry in indices {
                match entry {
                    None => items.push(CrumbItem {
                        label: "…".to_string(),
                        target: None,
                        kind: CrumbKind::Ellipsis,
                        drop_dir: None,
                    }),
                    Some(idx) => {
                        let p = &chain[idx];
                        let kind = if *p == home {
                            CrumbKind::VectorPlace(VectorIcon::House)
                        } else if p == Path::new("/") {
                            CrumbKind::VectorPlace(VectorIcon::HardDrive)
                        } else if *p == trash_dir {
                            CrumbKind::VectorPlace(VectorIcon::Trash)
                        } else {
                            CrumbKind::Folder(p.clone())
                        };
                        items.push(CrumbItem {
                            label: crumb_display_name(p),
                            target: Some(p.clone()),
                            kind,
                            drop_dir: (!p.as_os_str().is_empty() && *p != trash_dir)
                                .then(|| p.clone()),
                        });
                    }
                }
            }
        }

        if let Some(ref sel) = snap.selected {
            if sel.path != snap.location {
                let nav_target = if sel.is_dir {
                    sel.path.clone()
                } else {
                    sel.path
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| snap.location.clone())
                };
                items.push(CrumbItem {
                    label: sel.name.clone(),
                    target: Some(nav_target),
                    kind: CrumbKind::SelectedEntry(sel.clone(), snap.selected_tag_hex.clone()),
                    drop_dir: sel.is_dir.then(|| sel.path.clone()),
                });
            }
        }

        let count = items.len();
        for (pos, item) in items.into_iter().enumerate() {
            if pos > 0 {
                let sep = glass::vector_icon_picture(VectorIcon::ChevronRight, tertiary, 8, scale);
                sep.add_css_class("finder-crumb-sep");
                self.crumbs_flow.append(&sep);
            }

            if matches!(item.kind, CrumbKind::Ellipsis) {
                let dots = gtk::Label::new(Some(&item.label));
                dots.add_css_class("finder-crumb");
                self.crumbs_flow.append(&dots);
                continue;
            }

            let is_last = pos + 1 == count;
            let btn = gtk::Button::new();
            btn.add_css_class("finder-crumb");
            if is_last {
                btn.add_css_class("finder-crumb-current");
            }

            let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            hbox.set_valign(gtk::Align::Center);

            let icon_pic = match item.kind {
                CrumbKind::VectorPlace(vi) => glass::vector_icon_picture(vi, muted, 14, scale),
                CrumbKind::Folder(ref dir_path) => {
                    let tex = artwork::render_folder_icon(dir_path, None, false, false, 14, dark, scale);
                    glass::picture_for_texture(tex, 14)
                }
                CrumbKind::SelectedEntry(ref entry, ref tag_hex) => {
                    let tex = artwork::render_file_icon(
                        entry,
                        None,
                        tag_hex.as_deref(),
                        false,
                        14,
                        dark,
                        scale,
                    );
                    glass::picture_for_texture(tex, 14)
                }
                CrumbKind::Ellipsis => unreachable!(),
            };
            hbox.append(&icon_pic);

            let lbl = gtk::Label::new(Some(&item.label));
            lbl.set_ellipsize(pango::EllipsizeMode::End);
            lbl.set_max_width_chars(28);
            hbox.append(&lbl);
            btn.set_child(Some(&hbox));

            if let Some(target_path) = item.target {
                let nav_cb = Rc::clone(&self.callbacks.on_navigate_crumb);
                btn.connect_clicked(move |_| {
                    nav_cb(target_path.clone());
                });
            }
            if let Some(drop_dir) = item.drop_dir {
                attach_dir_drop_target(
                    &btn,
                    drop_dir,
                    Rc::clone(&self.callbacks.on_drop_files_to_dir),
                );
            }

            self.crumbs_flow.append(&btn);
        }
    }

    fn apply_button_layout(&self, layout: &str) {
        let (left, right) = split_button_layout(layout);
        let show_left = !self.sidebar_visible.get() && !left.is_empty();
        self.fallback_traffic.set_visible(show_left);

        if !right.is_empty() {
            self.right_controls
                .set_decoration_layout(Some(&format!(":{right}")));
            self.right_controls.set_visible(true);
        } else {
            self.right_controls.set_visible(false);
        }
    }

    fn close_search(&self) {
        self.search_sync_guard.set(true);
        self.search_open.set(false);
        self.search_entry.set_text("");
        self.search_sync_guard.set(false);
        (self.callbacks.on_search_closed)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestor_chain_builds_root_to_leaf() {
        assert_eq!(ancestor_chain(Path::new("/")), vec![PathBuf::from("/")]);
        assert_eq!(
            ancestor_chain(Path::new("/home/takeshi/Documents")),
            vec![
                PathBuf::from("/"),
                PathBuf::from("/home"),
                PathBuf::from("/home/takeshi"),
                PathBuf::from("/home/takeshi/Documents"),
            ]
        );
    }

    #[test]
    fn pathbar_chain_starts_at_home_or_root_appropriately() {
        let home = Path::new("/home/takeshi");
        let trash = Path::new("/home/takeshi/.local/share/Trash/files");

        assert_eq!(
            pathbar_dir_chain(home, home, trash),
            vec![PathBuf::from("/home/takeshi")]
        );
        assert_eq!(
            pathbar_dir_chain(Path::new("/home/takeshi/Documents/Work"), home, trash),
            vec![
                PathBuf::from("/home/takeshi"),
                PathBuf::from("/home/takeshi/Documents"),
                PathBuf::from("/home/takeshi/Documents/Work"),
            ]
        );
        assert_eq!(
            pathbar_dir_chain(Path::new("/etc/nixos"), home, trash),
            vec![
                PathBuf::from("/"),
                PathBuf::from("/etc"),
                PathBuf::from("/etc/nixos"),
            ]
        );
        assert_eq!(
            pathbar_dir_chain(trash, home, trash),
            vec![PathBuf::from("/home/takeshi/.local/share/Trash/files")]
        );
    }
}
