use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use finder_model::{tr, SortKey, TagDef, ViewMode};
use finder_ops::{can_send_airdrop, is_supported_archive, NautilusScript};
use gio::prelude::*;
use gtk::prelude::*;

pub struct MenuActions {
    pub undo: gio::SimpleAction,
    pub redo: gio::SimpleAction,
    pub open: gio::SimpleAction,
    pub open_with: gio::SimpleAction,
    pub quick_look: gio::SimpleAction,
    pub airdrop: gio::SimpleAction,
    pub compress: gio::SimpleAction,
    pub extract_here: gio::SimpleAction,
    pub extract_to_subfolder: gio::SimpleAction,
    pub extract_to: gio::SimpleAction,
    pub copy: gio::SimpleAction,
    pub copy_path: gio::SimpleAction,
    pub cut: gio::SimpleAction,
    pub paste: gio::SimpleAction,
    pub duplicate: gio::SimpleAction,
    pub rename: gio::SimpleAction,
    pub move_to_trash: gio::SimpleAction,
    pub delete_immediately: gio::SimpleAction,
    pub restore: gio::SimpleAction,
    pub empty_trash: gio::SimpleAction,
    pub get_info: gio::SimpleAction,
    pub add_to_favorites: gio::SimpleAction,
    pub open_in_terminal: gio::SimpleAction,
    pub show_in_enclosing: gio::SimpleAction,
    pub new_folder: gio::SimpleAction,
    pub close_tab: gio::SimpleAction,
    pub go_back: gio::SimpleAction,
    pub go_forward: gio::SimpleAction,
    pub go_enclosing: gio::SimpleAction,
    pub view_icons: gio::SimpleAction,
    pub view_list: gio::SimpleAction,
    pub view_columns: gio::SimpleAction,
    pub sort_by: gio::SimpleAction,
    pub toggle_sort_order: gio::SimpleAction,
    pub toggle_folders_first: gio::SimpleAction,
    pub toggle_hidden: gio::SimpleAction,
    pub toggle_sidebar: gio::SimpleAction,
    pub toggle_preview: gio::SimpleAction,
    pub toggle_pathbar: gio::SimpleAction,
    pub toggle_statusbar: gio::SimpleAction,
    pub toggle_tabbar: gio::SimpleAction,
    pub toggle_terminal: gio::SimpleAction,
    pub toggle_tag: gio::SimpleAction,
    pub clear_tags: gio::SimpleAction,
    pub select_all: gio::SimpleAction,
}

#[derive(Clone)]
pub struct WindowActionHandlers {
    pub on_new_tab: Rc<dyn Fn()>,
    pub on_close_tab: Rc<dyn Fn()>,
    pub on_next_tab: Rc<dyn Fn()>,
    pub on_prev_tab: Rc<dyn Fn()>,
    pub on_new_window: Rc<dyn Fn()>,
    pub on_new_folder: Rc<dyn Fn()>,
    pub on_open: Rc<dyn Fn()>,
    pub on_open_with: Rc<dyn Fn()>,
    pub on_quick_look: Rc<dyn Fn()>,
    pub on_airdrop: Rc<dyn Fn()>,
    pub on_compress: Rc<dyn Fn()>,
    pub on_extract_here: Rc<dyn Fn()>,
    pub on_extract_to_subfolder: Rc<dyn Fn()>,
    pub on_extract_to: Rc<dyn Fn()>,
    pub on_copy: Rc<dyn Fn()>,
    pub on_copy_path: Rc<dyn Fn()>,
    pub on_cut: Rc<dyn Fn()>,
    pub on_paste: Rc<dyn Fn()>,
    pub on_duplicate: Rc<dyn Fn()>,
    pub on_rename: Rc<dyn Fn()>,
    pub on_move_to_trash: Rc<dyn Fn()>,
    pub on_delete_immediately: Rc<dyn Fn()>,
    pub on_restore: Rc<dyn Fn()>,
    pub on_empty_trash: Rc<dyn Fn()>,
    pub on_get_info: Rc<dyn Fn()>,
    pub on_add_to_favorites: Rc<dyn Fn()>,
    pub on_open_in_terminal: Rc<dyn Fn()>,
    pub on_show_in_enclosing: Rc<dyn Fn()>,
    pub on_undo: Rc<dyn Fn()>,
    pub on_redo: Rc<dyn Fn()>,
    pub on_select_all: Rc<dyn Fn()>,
    pub on_find: Rc<dyn Fn()>,
    pub on_set_view_mode: Rc<dyn Fn(ViewMode)>,
    pub on_set_sort_key: Rc<dyn Fn(SortKey)>,
    pub on_toggle_sort_order: Rc<dyn Fn()>,
    pub on_toggle_folders_first: Rc<dyn Fn()>,
    pub on_toggle_hidden: Rc<dyn Fn()>,
    pub on_toggle_sidebar: Rc<dyn Fn()>,
    pub on_toggle_preview: Rc<dyn Fn()>,
    pub on_toggle_pathbar: Rc<dyn Fn()>,
    pub on_toggle_statusbar: Rc<dyn Fn()>,
    pub on_toggle_tabbar: Rc<dyn Fn()>,
    pub on_toggle_terminal: Rc<dyn Fn()>,
    pub on_view_options: Rc<dyn Fn()>,
    pub on_preferences: Rc<dyn Fn()>,
    pub on_refresh: Rc<dyn Fn()>,
    pub on_zoom_in: Rc<dyn Fn()>,
    pub on_zoom_out: Rc<dyn Fn()>,
    pub on_go_back: Rc<dyn Fn()>,
    pub on_go_forward: Rc<dyn Fn()>,
    pub on_go_enclosing: Rc<dyn Fn()>,
    pub on_go_home: Rc<dyn Fn()>,
    pub on_go_desktop: Rc<dyn Fn()>,
    pub on_go_documents: Rc<dyn Fn()>,
    pub on_go_downloads: Rc<dyn Fn()>,
    pub on_go_applications: Rc<dyn Fn()>,
    pub on_go_to_folder: Rc<dyn Fn()>,
    pub on_connect_server: Rc<dyn Fn()>,
    pub on_toggle_tag: Rc<dyn Fn(String)>,
    pub on_clear_tags: Rc<dyn Fn()>,
    pub on_run_script: Rc<dyn Fn(PathBuf)>,
}

pub struct ContextMenuState {
    pub selected: Vec<PathBuf>,
    pub selected_is_dir: bool,
    pub in_trash: bool,
    pub is_virtual: bool,
    pub is_search: bool,
    pub can_paste: bool,
    pub scripts: Vec<NautilusScript>,
    pub common_tags: Vec<String>,
    pub has_any_tags: bool,
    pub all_tags: &'static [TagDef],
}

fn tag_dot_css_class(name: &str) -> &'static str {
    match name {
        "Red" => "tag-dot-red",
        "Orange" => "tag-dot-orange",
        "Yellow" => "tag-dot-yellow",
        "Green" => "tag-dot-green",
        "Blue" => "tag-dot-blue",
        "Purple" => "tag-dot-purple",
        _ => "tag-dot-gray",
    }
}

pub fn build_app_menubar() -> gio::Menu {
    let menubar = gio::Menu::new();

    // File menu (aligned with pulsar-finder-menu.json)
    let file_menu = gio::Menu::new();
    let f1 = gio::Menu::new();
    f1.append(Some(&tr("New Tab")), Some("win.new-tab"));
    f1.append(Some(&tr("New Window")), Some("win.new-window"));
    f1.append(Some(&tr("New Folder")), Some("win.new-folder"));
    file_menu.append_section(None, &f1);

    let f2 = gio::Menu::new();
    f2.append(Some(&tr("Open")), Some("win.open"));
    f2.append(Some(&tr("Get Info")), Some("win.get-info"));
    f2.append(Some(&tr("Rename")), Some("win.rename"));
    f2.append(Some(&tr("Duplicate")), Some("win.duplicate"));
    file_menu.append_section(None, &f2);

    let f_archive = gio::Menu::new();
    f_archive.append(Some(&tr("Compress…")), Some("win.compress"));
    f_archive.append(Some(&tr("Extract Here")), Some("win.extract-here"));
    f_archive.append(
        Some(&tr("Extract to Subfolder")),
        Some("win.extract-to-subfolder"),
    );
    f_archive.append(Some(&tr("Extract to…")), Some("win.extract-to"));
    file_menu.append_section(None, &f_archive);

    let f3 = gio::Menu::new();
    f3.append(Some(&tr("Move to Trash")), Some("win.move-to-trash"));
    f3.append(Some(&tr("Empty Trash")), Some("win.empty-trash"));
    file_menu.append_section(None, &f3);

    let f4 = gio::Menu::new();
    f4.append(Some(&tr("Close Tab")), Some("win.close-tab"));
    f4.append(Some(&tr("Quit")), Some("app.quit"));
    file_menu.append_section(None, &f4);
    menubar.append_submenu(Some("File"), &file_menu);

    // Edit menu
    let edit_menu = gio::Menu::new();
    let e1 = gio::Menu::new();
    e1.append(Some(&tr("Undo")), Some("win.undo"));
    e1.append(Some(&tr("Redo")), Some("win.redo"));
    edit_menu.append_section(None, &e1);

    let e2 = gio::Menu::new();
    e2.append(Some(&tr("Cut")), Some("win.cut"));
    e2.append(Some(&tr("Copy")), Some("win.copy"));
    e2.append(Some(&tr("Paste")), Some("win.paste"));
    e2.append(Some(&tr("Select All")), Some("win.select-all"));
    edit_menu.append_section(None, &e2);

    let e3 = gio::Menu::new();
    e3.append(Some(&tr("Search")), Some("win.find"));
    e3.append(Some(&tr("Preferences…")), Some("win.preferences"));
    edit_menu.append_section(None, &e3);
    menubar.append_submenu(Some("Edit"), &edit_menu);

    // View menu
    let view_menu = gio::Menu::new();
    let v1 = gio::Menu::new();
    v1.append(Some(&tr("Icons")), Some("win.view-icons"));
    v1.append(Some(&tr("List")), Some("win.view-list"));
    v1.append(Some(&tr("Columns")), Some("win.view-columns"));
    view_menu.append_section(None, &v1);

    let v2 = gio::Menu::new();
    v2.append(Some(&tr("Show Hidden Files")), Some("win.toggle-hidden"));
    v2.append(Some(&tr("Show Sidebar")), Some("win.toggle-sidebar"));
    v2.append(Some(&tr("Show Preview Pane")), Some("win.toggle-preview"));
    v2.append(Some(&tr("Show Path Bar")), Some("win.toggle-pathbar"));
    v2.append(Some(&tr("Show Status Bar")), Some("win.toggle-statusbar"));
    v2.append(Some(&tr("Show Tab Bar")), Some("win.toggle-tabbar"));
    v2.append(Some(&tr("Show Terminal")), Some("win.toggle-terminal"));
    view_menu.append_section(None, &v2);

    let v3 = gio::Menu::new();
    v3.append(Some(&tr("View Options…")), Some("win.view-options"));
    view_menu.append_section(None, &v3);
    menubar.append_submenu(Some("View"), &view_menu);

    // Go menu
    let go_menu = gio::Menu::new();
    let g1 = gio::Menu::new();
    g1.append(Some(&tr("Back")), Some("win.go-back"));
    g1.append(Some(&tr("Forward")), Some("win.go-forward"));
    g1.append(Some(&tr("Enclosing Folder")), Some("win.go-enclosing"));
    go_menu.append_section(None, &g1);

    let g2 = gio::Menu::new();
    g2.append(Some(&tr("Home")), Some("win.go-home"));
    g2.append(Some(&tr("Desktop")), Some("win.go-desktop"));
    g2.append(Some(&tr("Documents")), Some("win.go-documents"));
    g2.append(Some(&tr("Downloads")), Some("win.go-downloads"));
    g2.append(Some(&tr("Applications")), Some("win.go-applications"));
    go_menu.append_section(None, &g2);

    let g3 = gio::Menu::new();
    g3.append(Some(&tr("Go to Folder…")), Some("win.go-to-folder"));
    g3.append(Some(&tr("Connect to Server…")), Some("win.connect-server"));
    go_menu.append_section(None, &g3);
    menubar.append_submenu(Some("Go"), &go_menu);

    menubar
}

pub fn install_app_accels(app: &adw::Application) {
    app.set_accels_for_action("app.quit", &["<Ctrl>q"]);
    app.set_accels_for_action("win.new-tab", &["<Ctrl>t"]);
    app.set_accels_for_action("win.close-tab", &["<Ctrl>w"]);
    app.set_accels_for_action("win.new-window", &["<Ctrl>n"]);
    app.set_accels_for_action("win.new-folder", &["<Ctrl><Shift>n"]);
    app.set_accels_for_action("win.open", &["<Ctrl>o"]);
    app.set_accels_for_action("win.get-info", &["<Ctrl>i"]);
    app.set_accels_for_action("win.duplicate", &["<Ctrl>d"]);
    app.set_accels_for_action("win.undo", &["<Ctrl>z"]);
    app.set_accels_for_action("win.redo", &["<Ctrl><Shift>z", "<Ctrl>y"]);
    app.set_accels_for_action("win.cut", &["<Ctrl>x"]);
    app.set_accels_for_action("win.copy", &["<Ctrl>c"]);
    app.set_accels_for_action("win.paste", &["<Ctrl>v"]);
    app.set_accels_for_action("win.select-all", &["<Ctrl>a"]);
    app.set_accels_for_action("win.find", &["<Ctrl>f", "<Ctrl>l"]);
    app.set_accels_for_action("win.view-icons", &["<Ctrl>1"]);
    app.set_accels_for_action("win.view-list", &["<Ctrl>2"]);
    app.set_accels_for_action("win.view-columns", &["<Ctrl>3"]);
    app.set_accels_for_action("win.toggle-hidden", &["<Ctrl>h", "<Ctrl>greater"]);
    app.set_accels_for_action("win.toggle-preview", &["<Ctrl><Shift>p"]);
    app.set_accels_for_action("win.view-options", &["<Ctrl>j"]);
    app.set_accels_for_action("win.preferences", &["<Ctrl>comma"]);
    app.set_accels_for_action("win.go-back", &["<Alt>Left", "<Ctrl>bracketleft"]);
    app.set_accels_for_action("win.go-forward", &["<Alt>Right", "<Ctrl>bracketright"]);
    app.set_accels_for_action("win.go-enclosing", &["<Alt>Up"]);
    app.set_accels_for_action("win.go-home", &["<Ctrl><Shift>h"]);
    app.set_accels_for_action("win.go-desktop", &["<Ctrl><Shift>d"]);
    app.set_accels_for_action("win.go-documents", &["<Ctrl><Shift>o"]);
    app.set_accels_for_action("win.go-downloads", &["<Ctrl><Shift>l"]);
    app.set_accels_for_action("win.go-applications", &["<Ctrl><Shift>a"]);
    app.set_accels_for_action("win.go-to-folder", &["<Ctrl><Shift>g"]);
    app.set_accels_for_action("win.connect-server", &["<Ctrl>k"]);
    app.set_accels_for_action("win.refresh", &["F5", "<Ctrl>r"]);
    app.set_accels_for_action("win.rename", &["F2"]);
    app.set_accels_for_action("win.empty-trash", &["<Ctrl><Shift>Delete"]);
    app.set_accels_for_action("win.toggle-terminal", &["<Ctrl>grave"]);
}

pub fn build_sort_menu() -> gio::Menu {
    let menu = gio::Menu::new();

    let keys_section = gio::Menu::new();
    for (label, target) in [
        (tr("Name"), "name"),
        (tr("Date Modified"), "modified"),
        (tr("Size"), "size"),
        (tr("Kind"), "kind"),
    ] {
        let item = gio::MenuItem::new(Some(&label), None);
        item.set_action_and_target_value(Some("win.sort-by"), Some(&target.to_variant()));
        keys_section.append_item(&item);
    }
    menu.append_section(None, &keys_section);

    let opts_section = gio::Menu::new();
    opts_section.append(Some(&tr("Descending order")), Some("win.toggle-sort-order"));
    opts_section.append(
        Some(&tr("Keep Folders on Top")),
        Some("win.toggle-folders-first"),
    );
    opts_section.append(Some(&tr("Show Hidden Files")), Some("win.toggle-hidden"));
    menu.append_section(None, &opts_section);

    let vo_section = gio::Menu::new();
    vo_section.append(Some(&tr("View Options…")), Some("win.view-options"));
    menu.append_section(None, &vo_section);

    menu
}

pub fn build_action_menu() -> gio::Menu {
    let menu = gio::Menu::new();

    let s1 = gio::Menu::new();
    s1.append(Some(&tr("New Folder")), Some("win.new-folder"));
    s1.append(Some(&tr("New Tab")), Some("win.new-tab"));
    s1.append(Some(&tr("New Window")), Some("win.new-window"));
    menu.append_section(None, &s1);

    let s2 = gio::Menu::new();
    s2.append(Some(&tr("Get Info")), Some("win.get-info"));
    s2.append(Some(&tr("Compress…")), Some("win.compress"));
    s2.append(Some(&tr("Extract Here")), Some("win.extract-here"));
    s2.append(
        Some(&tr("Extract to Subfolder")),
        Some("win.extract-to-subfolder"),
    );
    s2.append(Some(&tr("Extract to…")), Some("win.extract-to"));
    s2.append(Some(&tr("Add to Favorites")), Some("win.add-to-favorites"));
    s2.append(Some(&tr("Open in Terminal")), Some("win.open-in-terminal"));
    menu.append_section(None, &s2);

    let s3 = gio::Menu::new();
    s3.append(Some(&tr("Go to Folder…")), Some("win.go-to-folder"));
    s3.append(Some(&tr("Connect to Server…")), Some("win.connect-server"));
    menu.append_section(None, &s3);

    let s4 = gio::Menu::new();
    s4.append(Some(&tr("Show Path Bar")), Some("win.toggle-pathbar"));
    s4.append(Some(&tr("Show Status Bar")), Some("win.toggle-statusbar"));
    s4.append(Some(&tr("Show Tab Bar")), Some("win.toggle-tabbar"));
    s4.append(Some(&tr("Show Terminal")), Some("win.toggle-terminal"));
    s4.append(Some(&tr("View Options…")), Some("win.view-options"));
    s4.append(Some(&tr("Preferences…")), Some("win.preferences"));
    menu.append_section(None, &s4);

    menu
}

fn simple_act(
    win: &adw::ApplicationWindow,
    name: &str,
    cb: Rc<dyn Fn()>,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new(name, None);
    action.connect_activate(move |_, _| cb());
    win.add_action(&action);
    action
}

fn toggle_act(
    win: &adw::ApplicationWindow,
    name: &str,
    initial: bool,
    cb: Rc<dyn Fn()>,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful(name, None, &initial.to_variant());
    action.connect_activate(move |_, _| cb());
    win.add_action(&action);
    action
}

pub fn register_window_actions(
    win: &adw::ApplicationWindow,
    h: WindowActionHandlers,
) -> MenuActions {
    let _new_tab = simple_act(win, "new-tab", h.on_new_tab);
    let close_tab = simple_act(win, "close-tab", h.on_close_tab);
    let _next_tab = simple_act(win, "next-tab", h.on_next_tab);
    let _prev_tab = simple_act(win, "prev-tab", h.on_prev_tab);
    let _new_window = simple_act(win, "new-window", h.on_new_window);
    let new_folder = simple_act(win, "new-folder", h.on_new_folder);

    let open = simple_act(win, "open", h.on_open);
    let open_with = simple_act(win, "open-with", h.on_open_with);
    let quick_look = simple_act(win, "quick-look", h.on_quick_look);
    let airdrop = simple_act(win, "airdrop", h.on_airdrop);
    let compress = simple_act(win, "compress", h.on_compress);
    let extract_here = simple_act(win, "extract-here", h.on_extract_here);
    let extract_to_subfolder =
        simple_act(win, "extract-to-subfolder", h.on_extract_to_subfolder);
    let extract_to = simple_act(win, "extract-to", h.on_extract_to);

    let copy = simple_act(win, "copy", h.on_copy);
    let copy_path = simple_act(win, "copy-path", h.on_copy_path);
    let cut = simple_act(win, "cut", h.on_cut);
    let paste = simple_act(win, "paste", h.on_paste);
    let duplicate = simple_act(win, "duplicate", h.on_duplicate);
    let rename = simple_act(win, "rename", h.on_rename);

    let move_to_trash = simple_act(win, "move-to-trash", h.on_move_to_trash);
    let delete_immediately = simple_act(win, "delete-immediately", h.on_delete_immediately);
    let restore = simple_act(win, "restore", h.on_restore);
    let empty_trash = simple_act(win, "empty-trash", h.on_empty_trash);

    let get_info = simple_act(win, "get-info", h.on_get_info);
    let add_to_favorites = simple_act(win, "add-to-favorites", h.on_add_to_favorites);
    let open_in_terminal = simple_act(win, "open-in-terminal", h.on_open_in_terminal);
    let show_in_enclosing = simple_act(win, "show-in-enclosing-folder", h.on_show_in_enclosing);

    let undo = simple_act(win, "undo", h.on_undo);
    let redo = simple_act(win, "redo", h.on_redo);
    let select_all = simple_act(win, "select-all", h.on_select_all);
    let _find = simple_act(win, "find", h.on_find);

    let view_icons = {
        let cb = Rc::clone(&h.on_set_view_mode);
        toggle_act(win, "view-icons", true, Rc::new(move || cb(ViewMode::Icons)))
    };
    let view_list = {
        let cb = Rc::clone(&h.on_set_view_mode);
        toggle_act(win, "view-list", false, Rc::new(move || cb(ViewMode::List)))
    };
    let view_columns = {
        let cb = Rc::clone(&h.on_set_view_mode);
        toggle_act(
            win,
            "view-columns",
            false,
            Rc::new(move || cb(ViewMode::Columns)),
        )
    };

    let sort_by = gio::SimpleAction::new_stateful(
        "sort-by",
        Some(glib::VariantTy::STRING),
        &"name".to_variant(),
    );
    {
        let cb = Rc::clone(&h.on_set_sort_key);
        sort_by.connect_activate(move |_, param| {
            let Some(val) = param.and_then(|v| v.str()) else {
                return;
            };
            let key = match val {
                "modified" => SortKey::DateModified,
                "size" => SortKey::Size,
                "kind" => SortKey::Kind,
                _ => SortKey::Name,
            };
            cb(key);
        });
    }
    win.add_action(&sort_by);

    let toggle_sort_order = toggle_act(win, "toggle-sort-order", false, h.on_toggle_sort_order);
    let toggle_folders_first =
        toggle_act(win, "toggle-folders-first", true, h.on_toggle_folders_first);
    let toggle_hidden = toggle_act(win, "toggle-hidden", false, h.on_toggle_hidden);
    let toggle_sidebar = toggle_act(win, "toggle-sidebar", true, h.on_toggle_sidebar);
    let toggle_preview = toggle_act(win, "toggle-preview", false, h.on_toggle_preview);
    let toggle_pathbar = toggle_act(win, "toggle-pathbar", true, h.on_toggle_pathbar);
    let toggle_statusbar = toggle_act(win, "toggle-statusbar", true, h.on_toggle_statusbar);
    let toggle_tabbar = toggle_act(win, "toggle-tabbar", false, h.on_toggle_tabbar);
    let toggle_terminal = toggle_act(win, "toggle-terminal", false, h.on_toggle_terminal);

    let _view_options = simple_act(win, "view-options", h.on_view_options);
    let _preferences = simple_act(win, "preferences", h.on_preferences);
    let _refresh = simple_act(win, "refresh", h.on_refresh);
    let _zoom_in = simple_act(win, "zoom-in", h.on_zoom_in);
    let _zoom_out = simple_act(win, "zoom-out", h.on_zoom_out);

    let go_back = simple_act(win, "go-back", h.on_go_back);
    let go_forward = simple_act(win, "go-forward", h.on_go_forward);
    let go_enclosing = simple_act(win, "go-enclosing", h.on_go_enclosing);
    let _go_home = simple_act(win, "go-home", h.on_go_home);
    let _go_desktop = simple_act(win, "go-desktop", h.on_go_desktop);
    let _go_documents = simple_act(win, "go-documents", h.on_go_documents);
    let _go_downloads = simple_act(win, "go-downloads", h.on_go_downloads);
    let _go_applications = simple_act(win, "go-applications", h.on_go_applications);
    let _go_to_folder = simple_act(win, "go-to-folder", h.on_go_to_folder);
    let _connect_server = simple_act(win, "connect-server", h.on_connect_server);

    let toggle_tag = gio::SimpleAction::new("toggle-tag", Some(glib::VariantTy::STRING));
    {
        let cb = Rc::clone(&h.on_toggle_tag);
        toggle_tag.connect_activate(move |_, param| {
            if let Some(tag_name) = param.and_then(|v| v.str()) {
                cb(tag_name.to_string());
            }
        });
    }
    win.add_action(&toggle_tag);

    let clear_tags = simple_act(win, "clear-tags", h.on_clear_tags);

    let run_script = gio::SimpleAction::new("run-script", Some(glib::VariantTy::STRING));
    {
        let cb = Rc::clone(&h.on_run_script);
        run_script.connect_activate(move |_, param| {
            if let Some(path_str) = param.and_then(|v| v.str()) {
                cb(PathBuf::from(path_str));
            }
        });
    }
    win.add_action(&run_script);

    MenuActions {
        undo,
        redo,
        open,
        open_with,
        quick_look,
        airdrop,
        compress,
        extract_here,
        extract_to_subfolder,
        extract_to,
        copy,
        copy_path,
        cut,
        paste,
        duplicate,
        rename,
        move_to_trash,
        delete_immediately,
        restore,
        empty_trash,
        get_info,
        add_to_favorites,
        open_in_terminal,
        show_in_enclosing,
        new_folder,
        close_tab,
        go_back,
        go_forward,
        go_enclosing,
        view_icons,
        view_list,
        view_columns,
        sort_by,
        toggle_sort_order,
        toggle_folders_first,
        toggle_hidden,
        toggle_sidebar,
        toggle_preview,
        toggle_pathbar,
        toggle_statusbar,
        toggle_tabbar,
        toggle_terminal,
        toggle_tag,
        clear_tags,
        select_all,
    }
}

fn build_scripts_submenu(scripts: &[NautilusScript]) -> gio::Menu {
    let root = gio::Menu::new();
    let mut submenus: BTreeMap<String, gio::Menu> = BTreeMap::new();
    let mut root_items = Vec::new();

    for script in scripts {
        let components: Vec<String> = script
            .relative_path
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if components.len() <= 1 {
            root_items.push(script);
        } else {
            let group_name = components[0].clone();
            let menu = submenus.entry(group_name).or_insert_with(gio::Menu::new);
            let label = components[1..].join("/");
            let item = gio::MenuItem::new(Some(&label), None);
            let target = script.path.to_string_lossy().into_owned();
            item.set_action_and_target_value(Some("win.run-script"), Some(&target.to_variant()));
            menu.append_item(&item);
        }
    }

    for (folder_name, submenu) in submenus {
        root.append_submenu(Some(&folder_name), &submenu);
    }
    for script in root_items {
        let item = gio::MenuItem::new(Some(&script.name), None);
        let target = script.path.to_string_lossy().into_owned();
        item.set_action_and_target_value(Some("win.run-script"), Some(&target.to_variant()));
        root.append_item(&item);
    }

    root
}

fn build_tags_row_widget(
    state: &ContextMenuState,
    popover: &gtk::PopoverMenu,
    on_toggle_tag: &Rc<dyn Fn(String)>,
    on_clear_tags: &Rc<dyn Fn()>,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 4);
    outer.set_margin_top(6);
    outer.set_margin_bottom(6);
    outer.set_margin_start(10);
    outer.set_margin_end(10);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let title = gtk::Label::new(Some(&tr("Tags")));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.add_css_class("finder-muted");
    header.append(&title);

    if state.has_any_tags {
        let clear_btn = gtk::Button::with_label(&tr("Clear Tags"));
        clear_btn.add_css_class("flat");
        clear_btn.add_css_class("caption");
        let pop_weak = popover.downgrade();
        let clear_cb = Rc::clone(on_clear_tags);
        clear_btn.connect_clicked(move |_| {
            clear_cb();
            if let Some(p) = pop_weak.upgrade() {
                p.popdown();
            }
        });
        header.append(&clear_btn);
    }
    outer.append(&header);

    let dots_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    dots_row.set_halign(gtk::Align::Start);

    for def in state.all_tags {
        let btn = gtk::Button::new();
        btn.add_css_class("flat");
        btn.add_css_class("circular");
        btn.set_tooltip_text(Some(&tr(def.name)));

        let is_active = state.common_tags.iter().any(|t| t == def.name);
        if is_active {
            btn.add_css_class("tag-pill-active");
        }

        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("tag-dot");
        dot.add_css_class(tag_dot_css_class(def.name));
        dot.set_size_request(14, 14);
        dot.set_halign(gtk::Align::Center);
        dot.set_valign(gtk::Align::Center);
        btn.set_child(Some(&dot));

        let tag_name = def.name.to_string();
        let cb = Rc::clone(on_toggle_tag);
        let pop_weak = popover.downgrade();
        btn.connect_clicked(move |_| {
            cb(tag_name.clone());
            if let Some(p) = pop_weak.upgrade() {
                p.popdown();
            }
        });

        dots_row.append(&btn);
    }

    outer.append(&dots_row);
    outer.upcast()
}

pub fn show_context_menu(
    anchor: &gtk::Widget,
    x: f64,
    y: f64,
    state: &ContextMenuState,
    on_toggle_tag: Rc<dyn Fn(String)>,
    on_clear_tags: Rc<dyn Fn()>,
) -> gtk::PopoverMenu {
    let menu = gio::Menu::new();
    let mut include_tags_widget = false;

    if state.selected.is_empty() {
        // Background context menu
        if state.in_trash {
            let s1 = gio::Menu::new();
            s1.append(Some(&tr("Empty Trash")), Some("win.empty-trash"));
            s1.append(Some(&tr("Select All")), Some("win.select-all"));
            menu.append_section(None, &s1);

            let s2 = gio::Menu::new();
            s2.append(Some(&tr("View Options…")), Some("win.view-options"));
            s2.append(Some(&tr("Get Info")), Some("win.get-info"));
            menu.append_section(None, &s2);
        } else {
            if !state.is_virtual && !state.is_search {
                let s1 = gio::Menu::new();
                s1.append(Some(&tr("New Folder")), Some("win.new-folder"));
                if state.can_paste {
                    s1.append(Some(&tr("Paste")), Some("win.paste"));
                }
                menu.append_section(None, &s1);
            }

            let s2 = gio::Menu::new();
            s2.append(Some(&tr("Select All")), Some("win.select-all"));
            let sort_label = tr("Sort By: ");
            let sort_title = sort_label.trim_end_matches([':', '：', ' ']);
            s2.append_submenu(Some(sort_title), &build_sort_menu());
            menu.append_section(None, &s2);

            let s3 = gio::Menu::new();
            if !state.is_virtual && !state.is_search {
                s3.append(Some(&tr("Add to Favorites")), Some("win.add-to-favorites"));
                s3.append(Some(&tr("Open in Terminal")), Some("win.open-in-terminal"));
            }
            s3.append(Some(&tr("View Options…")), Some("win.view-options"));
            s3.append(Some(&tr("Get Info")), Some("win.get-info"));
            menu.append_section(None, &s3);
        }
    } else if state.in_trash {
        // Trash item context menu
        let s1 = gio::Menu::new();
        s1.append(Some(&tr("Restore")), Some("win.restore"));
        s1.append(
            Some(&tr("Delete Immediately")),
            Some("win.delete-immediately"),
        );
        menu.append_section(None, &s1);

        let s2 = gio::Menu::new();
        s2.append(Some(&tr("Get Info")), Some("win.get-info"));
        s2.append(Some(&tr("Empty Trash")), Some("win.empty-trash"));
        menu.append_section(None, &s2);
    } else {
        // Selection context menu
        let s_open = gio::Menu::new();
        s_open.append(Some(&tr("Open")), Some("win.open"));
        s_open.append(Some(&tr("Open With…")), Some("win.open-with"));
        s_open.append(Some(&tr("Quick Look")), Some("win.quick-look"));
        if can_send_airdrop(&state.selected, state.in_trash) {
            s_open.append(Some(&tr("File Sharing")), Some("win.airdrop"));
        }
        menu.append_section(None, &s_open);

        let s_archive = gio::Menu::new();
        s_archive.append(Some(&tr("Compress…")), Some("win.compress"));
        if !state.selected.is_empty() && state.selected.iter().all(|p| is_supported_archive(p)) {
            s_archive.append(Some(&tr("Extract Here")), Some("win.extract-here"));
            s_archive.append(
                Some(&tr("Extract to Subfolder")),
                Some("win.extract-to-subfolder"),
            );
            s_archive.append(Some(&tr("Extract to…")), Some("win.extract-to"));
        }
        menu.append_section(None, &s_archive);

        let s_edit = gio::Menu::new();
        s_edit.append(Some(&tr("Copy")), Some("win.copy"));
        s_edit.append(Some(&tr("Cut")), Some("win.cut"));
        s_edit.append(Some(&tr("Copy Path")), Some("win.copy-path"));
        if state.can_paste && state.selected.len() == 1 && state.selected_is_dir {
            s_edit.append(Some(&tr("Paste")), Some("win.paste"));
        }
        s_edit.append(Some(&tr("Duplicate")), Some("win.duplicate"));
        if state.selected.len() == 1 {
            s_edit.append(Some(&tr("Rename")), Some("win.rename"));
        }
        menu.append_section(None, &s_edit);

        // 7-color Tags dot row
        let s_tags = gio::Menu::new();
        let tags_item = gio::MenuItem::new(None, None);
        tags_item.set_attribute_value("custom", Some(&"tags-row".to_variant()));
        s_tags.append_item(&tags_item);
        menu.append_section(None, &s_tags);
        include_tags_widget = true;

        // Scripts submenu (if any executable scripts exist)
        if !state.scripts.is_empty() {
            let s_scripts = gio::Menu::new();
            let scripts_sub = build_scripts_submenu(&state.scripts);
            s_scripts.append_submenu(Some(&tr("Scripts")), &scripts_sub);
            menu.append_section(None, &s_scripts);
        }

        let s_extra = gio::Menu::new();
        if state.selected.len() == 1 && state.selected_is_dir {
            s_extra.append(Some(&tr("Add to Favorites")), Some("win.add-to-favorites"));
        }
        s_extra.append(Some(&tr("Open in Terminal")), Some("win.open-in-terminal"));
        if (state.is_virtual || state.is_search) && state.selected.len() == 1 {
            s_extra.append(
                Some(&tr("Show in Enclosing Folder")),
                Some("win.show-in-enclosing-folder"),
            );
        }
        menu.append_section(None, &s_extra);

        let s_trash = gio::Menu::new();
        s_trash.append(Some(&tr("Move to Trash")), Some("win.move-to-trash"));
        s_trash.append(
            Some(&tr("Delete Immediately")),
            Some("win.delete-immediately"),
        );
        menu.append_section(None, &s_trash);

        let s_info = gio::Menu::new();
        s_info.append(Some(&tr("Get Info")), Some("win.get-info"));
        menu.append_section(None, &s_info);
    }

    let popover = gtk::PopoverMenu::from_model(Some(&menu));
    if include_tags_widget {
        let tags_widget =
            build_tags_row_widget(state, &popover, &on_toggle_tag, &on_clear_tags);
        popover.add_child(&tags_widget, "tags-row");
    }

    popover.set_parent(anchor);
    popover.set_has_arrow(false);
    popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.popup();
    popover
}
