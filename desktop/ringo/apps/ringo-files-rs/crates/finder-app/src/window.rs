use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use adw::prelude::*;
use finder_model::{
    add_gtk_bookmark, filesystem_free_bytes, format_item_count, format_items_and_free,
    format_selected_count, is_in_trash, list_directory, parse_gnome_copied_files,
    parse_uri_list, sort_entries, tr, uri_to_local_path, user_dirs, user_trash_files_dir,
    ClipboardMode, ClipboardPayload, FileEntry, FinderPrefs, SortKey, SortOptions, SortOrder,
    TagManager, ViewMode,
};
use finder_ops::{
    can_send_airdrop, compress_paths, default_compress_stem, delete_permanently, duplicate_paths,
    empty_trash, extract_archive_with_mode, is_auto_extract_archive, is_supported_archive,
    launch_online_accounts, launch_spotlight, list_nautilus_scripts,
    move_to_trash, open_airdrop, open_in_terminal, open_path_default, rename_path,
    restore_from_trash, run_nautilus_script, search_files, ConflictResolution, DirWatcher,
    ExtractMode, FileOpKind, OpProgress, SearchQuery, UndoAction, UndoStack, WatchEvent,
};
use finder_preview::PreviewCache;
use finder_volumes::{mount_volume, unmount_or_eject_volume, VolumeAction, VolumeDevice};

use crate::chrome::{ChromeCallbacks, FinderChrome, TabHeaderInfo};
use crate::cli::{CliOptions, PickerMode};
use crate::dialogs;
use crate::menus::{
    self, register_window_actions, ContextMenuState, MenuActions, WindowActionHandlers,
};
use crate::quicklook::QuickLookWindow;
use crate::sidebar::{Sidebar, SidebarCallbacks};
use crate::terminal_pane::{
    clamp_terminal_height, EmbeddedTerminalPane, LogFilter, LogSource, TerminalPaneCallbacks,
    TerminalPaneMode, MIN_FILES_HEIGHT, MIN_TERMINAL_HEIGHT,
};
use crate::views::{FinderViewContainer, ViewHostCallbacks};

struct TabState {
    id: u64,
    location: PathBuf,
    history_back: Vec<(PathBuf, Option<String>)>,
    history_forward: Vec<(PathBuf, Option<String>)>,
    sidebar_row_id: Option<String>,
    entries: Vec<FileEntry>,
    selected_paths: Vec<PathBuf>,
    pending_select_paths: Vec<PathBuf>,
    search_query: String,
    search_contents: bool,
    search_active: bool,
    load_gen: u64,
    search_cancel: Option<Arc<AtomicBool>>,
    free_bytes: Option<u64>,
}

enum OpThreadMsg {
    Progress(OpProgress),
    NeedConflict {
        src: PathBuf,
        dst: PathBuf,
        reply: mpsc::SyncSender<(ConflictResolution, bool)>,
    },
    Finished {
        kind: FileOpKind,
        created_or_moved: Vec<PathBuf>,
        undo: Option<UndoAction>,
        errors: Vec<String>,
        cancelled: bool,
    },
}

pub struct FinderWindow {
    window: adw::ApplicationWindow,
    inner: Rc<WindowInner>,
}

struct WindowInner {
    app: adw::Application,
    window: adw::ApplicationWindow,
    picker_mode: PickerMode,
    picker_title_override: Option<String>,
    picker_exit_code: Rc<Cell<u8>>,
    picker_finished: Cell<bool>,
    is_smoke_test: bool,
    prefs: Rc<RefCell<FinderPrefs>>,
    tags: Rc<RefCell<TagManager>>,
    preview_cache: Rc<PreviewCache>,
    undo_stack: RefCell<UndoStack>,
    internal_clipboard: RefCell<Option<ClipboardPayload>>,
    tabs: RefCell<Vec<TabState>>,
    active_tab_idx: Cell<usize>,
    next_tab_id: Cell<u64>,
    sidebar: Rc<Sidebar>,
    chrome: Rc<FinderChrome>,
    view: Rc<FinderViewContainer>,
    content_paned: gtk::Paned,
    terminal_pane: Rc<EmbeddedTerminalPane>,
    terminal_visible: Cell<bool>,
    terminal_height: Cell<i32>,
    terminal_pos_guard: Cell<bool>,
    last_terminal_cwd: RefCell<Option<PathBuf>>,
    next_op_id: Cell<u64>,
    actions: RefCell<Option<MenuActions>>,
    quicklook: RefCell<Option<Rc<QuickLookWindow>>>,
    show_tab_bar: Cell<bool>,
    search_debounce: Rc<RefCell<Option<glib::SourceId>>>,
    active_watcher: RefCell<Option<(PathBuf, DirWatcher, mpsc::Receiver<WatchEvent>)>>,
    watcher_timer_running: Cell<bool>,
    op_running: Cell<bool>,
    op_cancel: RefCell<Option<Arc<AtomicBool>>>,
    context_popover: Rc<RefCell<Option<gtk::PopoverMenu>>>,
}

fn is_recents_path(path: &Path) -> bool {
    path == Path::new("recents:")
}

fn is_tag_path(path: &Path) -> Option<&str> {
    path.to_str().and_then(|s| s.strip_prefix("tag:"))
}

fn is_virtual_path(path: &Path) -> bool {
    is_recents_path(path) || is_tag_path(path).is_some()
}

fn location_display_title(path: &Path) -> String {
    if is_recents_path(path) {
        return tr("Recents").into_owned();
    }
    if let Some(tag_name) = is_tag_path(path) {
        return tr(tag_name).into_owned();
    }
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

fn is_text_input_focused(window: &adw::ApplicationWindow) -> bool {
    let Some(focus) = gtk::prelude::RootExt::focus(window) else {
        return false;
    };
    focus.is::<gtk::Editable>()
        || focus.is::<gtk::Text>()
        || focus.is::<gtk::TextView>()
        || focus.is::<gtk::Entry>()
        || focus.is::<gtk::SearchEntry>()
        || focus.is::<ringo_term_widget::RingoTerminalWidget>()
}

fn is_button_focused(window: &adw::ApplicationWindow) -> bool {
    let Some(focus) = gtk::prelude::RootExt::focus(window) else {
        return false;
    };
    focus.is::<gtk::Button>()
        || focus.is::<gtk::ToggleButton>()
        || focus.is::<gtk::CheckButton>()
        || focus.is::<gtk::MenuButton>()
        || focus.is::<gtk::Switch>()
}

fn same_parent_dir(src: &Path, dest_dir: &Path) -> bool {
    let Some(parent) = src.parent() else {
        return false;
    };
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(parent), std::fs::canonicalize(dest_dir)) {
        return a == b;
    }
    parent == dest_dir
}

fn is_remote_non_trash_uri(raw: &str) -> bool {
    !raw.starts_with("trash:") && finder_model::is_non_native_uri(raw)
}

fn resolve_target_path(raw: &str) -> Option<(PathBuf, Option<PathBuf>)> {
    if let Some(rest) = raw
        .strip_prefix("trash:///")
        .or_else(|| raw.strip_prefix("trash://"))
        .or_else(|| (raw == "trash:").then_some(""))
    {
        let trash_dir = user_trash_files_dir();
        let _ = std::fs::create_dir_all(&trash_dir);
        let rel = rest.trim_matches('/');
        if !rel.is_empty() {
            let decoded = percent_encoding::percent_decode_str(rel).decode_utf8_lossy();
            let safe = decoded
                .split('/')
                .all(|seg| !seg.is_empty() && seg != "." && seg != "..");
            if safe {
                let candidate = trash_dir.join(decoded.as_ref());
                if std::fs::symlink_metadata(&candidate).is_ok() {
                    if candidate.is_dir() {
                        return Some((candidate, None));
                    }
                    let parent = candidate
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| trash_dir.clone());
                    return Some((parent, Some(candidate)));
                }
            }
        }
        return Some((trash_dir, None));
    }
    if is_remote_non_trash_uri(raw) {
        return gio::File::for_uri(raw).path().map(|p| (p, None));
    }
    if raw == "recents:" || raw.starts_with("tag:") {
        return Some((PathBuf::from(raw), None));
    }
    let path = uri_to_local_path(raw)?;
    if path.is_dir() {
        Some((path, None))
    } else if std::fs::symlink_metadata(&path).is_ok() {
        let parent = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        Some((parent, Some(path)))
    } else if path.parent().is_some_and(|p| p.is_dir()) {
        let parent = path.parent().unwrap().to_path_buf();
        Some((parent, None))
    } else {
        Some((path, None))
    }
}

fn resolve_initial_tabs(opts: &CliOptions, prefs: &FinderPrefs) -> Vec<(PathBuf, Option<PathBuf>)> {
    if let Some(ref sel) = opts.select_path {
        let parent = sel
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        return vec![(parent, Some(sel.clone()))];
    }

    if let Some(ref prop) = opts.properties_path {
        let folder = if prop.is_dir() {
            prop.clone()
        } else {
            prop.parent()
                .filter(|p| p.is_dir())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| user_dirs().home)
        };
        return vec![(folder, Some(prop.clone()))];
    }

    if let Some(ref dir) = opts.directory {
        if let Some(resolved) = resolve_target_path(&dir.to_string_lossy()) {
            return vec![resolved];
        }
    }

    let mut out = Vec::new();
    for t in &opts.targets {
        if let Some(resolved) = resolve_target_path(t) {
            out.push(resolved);
        }
    }
    if !out.is_empty() {
        return out;
    }

    let fallback = prefs
        .default_folder
        .as_ref()
        .filter(|p| p.is_dir())
        .cloned()
        .unwrap_or_else(|| user_dirs().home);
    vec![(fallback, None)]
}

fn sort_options_from_prefs(prefs: &FinderPrefs) -> SortOptions {
    SortOptions {
        key: prefs.sort_key,
        order: prefs.sort_order,
        folders_first: prefs.folders_first,
        show_hidden: prefs.show_hidden,
    }
}

fn common_and_any_tags(tags: &mut TagManager, paths: &[PathBuf]) -> (Vec<String>, bool) {
    if paths.is_empty() {
        return (Vec::new(), false);
    }
    let mut has_any = false;
    let mut intersection: Option<BTreeSet<String>> = None;
    for p in paths {
        let file_tags: BTreeSet<String> = tags.tags_for(p).into_iter().collect();
        if !file_tags.is_empty() {
            has_any = true;
        }
        intersection = Some(match intersection {
            None => file_tags,
            Some(prev) => prev.intersection(&file_tags).cloned().collect(),
        });
    }
    (
        intersection
            .map(|s| s.into_iter().collect())
            .unwrap_or_default(),
        has_any,
    )
}

async fn read_clipboard_bytes(clipboard: &gdk::Clipboard, mime: &str) -> Option<String> {
    let (stream, _) = clipboard
        .read_future(&[mime], glib::Priority::DEFAULT)
        .await
        .ok()?;
    let mut bytes = Vec::new();
    let max_bytes = 4 * 1024 * 1024;
    while bytes.len() < max_bytes {
        let chunk = stream
            .read_bytes_future(65536, glib::Priority::DEFAULT)
            .await
            .ok()?;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).ok()
}

impl FinderWindow {
    pub fn new(
        app: &adw::Application,
        opts: &CliOptions,
        picker_exit_code: Rc<Cell<u8>>,
    ) -> Self {
        let prefs_val = FinderPrefs::load();
        let prefs = Rc::new(RefCell::new(prefs_val.clone()));
        let tags = Rc::new(RefCell::new(TagManager::new()));
        let preview_cache = Rc::new(PreviewCache::new(256));

        let builder = adw::ApplicationWindow::builder()
            .application(app)
            .default_width(prefs_val.window_width.max(680))
            .default_height(prefs_val.window_height.max(440))
            .title(&*tr("Files(RS)"));
        let window = builder.build();
        window.add_css_class("finder-window");
        window.set_show_menubar(false);

        let initial_tabs_specs = resolve_initial_tabs(opts, &prefs_val);
        let mut init_tabs = Vec::with_capacity(initial_tabs_specs.len());
        let mut next_id = 1u64;
        for (loc, sel) in initial_tabs_specs {
            let pending = sel.into_iter().collect();
            init_tabs.push(TabState {
                id: next_id,
                location: loc,
                history_back: Vec::new(),
                history_forward: Vec::new(),
                sidebar_row_id: None,
                entries: Vec::new(),
                selected_paths: Vec::new(),
                pending_select_paths: pending,
                search_query: String::new(),
                search_contents: prefs_val.search_contents_default,
                search_active: false,
                load_gen: 0,
                search_cancel: None,
                free_bytes: None,
            });
            next_id += 1;
        }

        // Deferred weak handle so callbacks inside Sidebar / Chrome / Views can reference WindowInner
        let inner_slot: Rc<RefCell<Option<Rc<WindowInner>>>> = Rc::new(RefCell::new(None));

        let sidebar_cbs = {
            let slot = Rc::clone(&inner_slot);
            SidebarCallbacks {
                on_navigate: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |path, row_id| {
                        if let Some(ref w) = *slot.borrow() {
                            w.navigate_to(path, row_id, true);
                        }
                    }
                }),
                on_open_new_tab: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |path, row_id| {
                        if let Some(ref w) = *slot.borrow() {
                            w.open_new_tab_at(path, row_id, None);
                        }
                    }
                }),
                on_launch_applications: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            if let Err(e) = launch_spotlight() {
                                dialogs::show_error_dialog(
                                    Some(w.window.upcast_ref()),
                                    &tr("Cannot open"),
                                    &e.to_string(),
                                );
                            }
                        }
                    }
                }),
                on_add_cloud_account: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            if let Err(e) = launch_online_accounts() {
                                dialogs::show_error_dialog(
                                    Some(w.window.upcast_ref()),
                                    &tr("Cannot open"),
                                    &e.to_string(),
                                );
                            }
                        }
                    }
                }),
                on_open_trash: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |trash_dir| {
                        if let Some(ref w) = *slot.borrow() {
                            w.open_trash_location(trash_dir);
                        }
                    }
                }),
                on_empty_trash: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.cmd_empty_trash();
                        }
                    }
                }),
                on_drop_files: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |sources, dest, copy| {
                        if let Some(ref w) = *slot.borrow() {
                            w.start_transfer_op(sources, dest, copy);
                        }
                    }
                }),
                on_drop_trash: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |sources| {
                        if let Some(ref w) = *slot.borrow() {
                            w.trash_paths_async(sources);
                        }
                    }
                }),
                on_bookmarks_changed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.sync_sidebar_selection();
                        }
                    }
                }),
                on_mount_volume: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |dev| {
                        if let Some(ref w) = *slot.borrow() {
                            w.mount_device_async(dev);
                        }
                    }
                }),
                on_eject_volume: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |dev| {
                        if let Some(ref w) = *slot.borrow() {
                            w.eject_device_async(dev);
                        }
                    }
                }),
                on_volumes_updated: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |vols| {
                        if let Some(ref w) = *slot.borrow() {
                            w.on_volumes_refreshed(vols);
                        }
                    }
                }),
            }
        };

        let sidebar = Rc::new(Sidebar::new(
            window.upcast_ref(),
            Rc::clone(&tags),
            sidebar_cbs,
        ));

        let chrome_cbs = {
            let slot = Rc::clone(&inner_slot);
            ChromeCallbacks {
                on_back: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.go_back();
                        }
                    }
                }),
                on_forward: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.go_forward();
                        }
                    }
                }),
                on_toggle_sidebar: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.toggle_sidebar();
                        }
                    }
                }),
                on_set_view_mode: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |mode| {
                        if let Some(ref w) = *slot.borrow() {
                            w.set_view_mode(mode);
                        }
                    }
                }),
                on_search_changed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |query, contents| {
                        if let Some(ref w) = *slot.borrow() {
                            w.handle_search_input(query, contents);
                        }
                    }
                }),
                on_search_closed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.close_search();
                        }
                    }
                }),
                on_search_submit: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.view.focus_active();
                        }
                    }
                }),
                on_switch_tab: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |tab_id| {
                        if let Some(ref w) = *slot.borrow() {
                            w.switch_to_tab_id(tab_id);
                        }
                    }
                }),
                on_close_tab: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |tab_id| {
                        if let Some(ref w) = *slot.borrow() {
                            w.close_tab_id(tab_id);
                        }
                    }
                }),
                on_new_tab: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.cmd_new_tab();
                        }
                    }
                }),
                on_drop_files_to_tab: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |tab_id, paths, copy| {
                        if let Some(ref w) = *slot.borrow() {
                            w.drop_files_onto_tab(tab_id, paths, copy);
                        }
                    }
                }),
                on_navigate_crumb: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |path| {
                        if let Some(ref w) = *slot.borrow() {
                            w.navigate_to(path, None, true);
                        }
                    }
                }),
                on_drop_files_to_dir: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |sources, dest, copy| {
                        if let Some(ref w) = *slot.borrow() {
                            w.start_transfer_op(sources, dest, copy);
                        }
                    }
                }),
                on_empty_trash: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.cmd_empty_trash();
                        }
                    }
                }),
                on_eject_current: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.eject_current_device();
                        }
                    }
                }),
                on_icon_size_changed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |px| {
                        if let Some(ref w) = *slot.borrow() {
                            w.set_icon_size_exact(px);
                        }
                    }
                }),
                on_cancel_op: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.cancel_active_op();
                        }
                    }
                }),
                on_toggle_terminal: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.toggle_terminal();
                        }
                    }
                }),
                on_picker_cancel: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.finish_picker_cancel();
                        }
                    }
                }),
                on_picker_confirm: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |filename| {
                        if let Some(ref w) = *slot.borrow() {
                            w.finish_picker_confirm(filename);
                        }
                    }
                }),
            }
        };

        let chrome = Rc::new(FinderChrome::new(
            window.upcast_ref(),
            opts.picker_mode,
            opts.filename.as_deref(),
            opts.accept_label.as_deref(),
            chrome_cbs,
        ));

        let view_cbs = {
            let slot = Rc::clone(&inner_slot);
            ViewHostCallbacks {
                on_navigate: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |path| {
                        if let Some(ref w) = *slot.borrow() {
                            w.navigate_to(path, None, true);
                        }
                    }
                }),
                on_open: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |path| {
                        if let Some(ref w) = *slot.borrow() {
                            w.handle_item_activated(path);
                        }
                    }
                }),
                on_selection_changed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |paths| {
                        if let Some(ref w) = *slot.borrow() {
                            w.handle_selection_changed(paths);
                        }
                    }
                }),
                on_context_menu: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |paths, x, y, anchor| {
                        if let Some(ref w) = *slot.borrow() {
                            w.handle_context_menu(paths, x, y, anchor);
                        }
                    }
                }),
                on_rename: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |path, new_name| {
                        if let Some(ref w) = *slot.borrow() {
                            w.perform_rename(path, new_name);
                        }
                    }
                }),
                on_drop_files: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |sources, dest, copy| {
                        if let Some(ref w) = *slot.borrow() {
                            w.start_transfer_op(sources, dest, copy);
                        }
                    }
                }),
                on_sort_requested: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |key| {
                        if let Some(ref w) = *slot.borrow() {
                            w.handle_sort_requested(key);
                        }
                    }
                }),
            }
        };

        let view = Rc::new(FinderViewContainer::new(
            Rc::clone(&preview_cache),
            Rc::clone(&tags),
            view_cbs,
        ));
        view.set_mode(prefs_val.view_mode);
        view.set_icon_size(prefs_val.icon_size);
        view.set_sort_options(sort_options_from_prefs(&prefs_val));
        view.set_sort_indicator(prefs_val.sort_key, prefs_val.sort_order);
        view.set_preview_pane_visible(prefs_val.show_preview_pane);

        let terminal_cbs = {
            let slot = Rc::clone(&inner_slot);
            TerminalPaneCallbacks {
                on_cwd_changed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |dir| {
                        if let Some(ref w) = *slot.borrow() {
                            w.handle_terminal_cwd_changed(dir);
                        }
                    }
                }),
                on_command_finished: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.load_active_tab(true);
                        }
                    }
                }),
                on_close_requested: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.set_terminal_visible(false);
                        }
                    }
                }),
                on_open_external: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        if let Some(ref w) = *slot.borrow() {
                            w.cmd_open_in_terminal();
                        }
                    }
                }),
                on_request_selected_paths: Rc::new({
                    let slot = Rc::clone(&slot);
                    move || {
                        slot.borrow()
                            .as_ref()
                            .map(|w| w.view.selected_paths())
                            .unwrap_or_default()
                    }
                }),
                on_sync_cwd_toggled: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |enabled| {
                        if let Some(ref w) = *slot.borrow() {
                            w.prefs.borrow_mut().terminal_sync_cwd = enabled;
                            w.save_prefs();
                        }
                    }
                }),
                on_drag_resize_delta: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |dy| {
                        if let Some(ref w) = *slot.borrow() {
                            w.adjust_terminal_height_by_drag(dy);
                        }
                    }
                }),
                on_reveal_path: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |path| {
                        if let Some(ref w) = *slot.borrow() {
                            w.reveal_path_from_log(path);
                        }
                    }
                }),
                on_mode_changed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |mode| {
                        if let Some(ref w) = *slot.borrow() {
                            if !w.is_smoke_test {
                                w.prefs.borrow_mut().terminal_mode = mode.as_pref().to_string();
                                w.save_prefs();
                            }
                        }
                    }
                }),
                on_split_percent_changed: Rc::new({
                    let slot = Rc::clone(&slot);
                    move |pct| {
                        if let Some(ref w) = *slot.borrow() {
                            if !w.is_smoke_test {
                                w.prefs.borrow_mut().terminal_split_percent = pct;
                                w.save_prefs();
                            }
                        }
                    }
                }),
            }
        };
        let terminal_pane = Rc::new(EmbeddedTerminalPane::new(
            prefs_val.terminal_sync_cwd,
            TerminalPaneMode::from_pref(&prefs_val.terminal_mode),
            prefs_val.terminal_split_percent,
            terminal_cbs,
        ));
        terminal_pane.widget().set_visible(false);

        // Assemble main layout
        let right_vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        right_vbox.add_css_class("finder-view-canvas");
        right_vbox.set_hexpand(true);
        right_vbox.set_vexpand(true);
        right_vbox.append(&chrome.toolbar_handle);
        right_vbox.append(&chrome.tabbar_box);

        let view_widget = view.widget();
        view_widget.set_vexpand(true);
        view_widget.set_hexpand(true);

        let content_paned = gtk::Paned::new(gtk::Orientation::Vertical);
        content_paned.add_css_class("finder-terminal-paned");
        content_paned.set_hexpand(true);
        content_paned.set_vexpand(true);
        content_paned.set_wide_handle(true);
        content_paned.set_start_child(Some(view_widget));
        content_paned.set_end_child(Some(terminal_pane.widget()));
        content_paned.set_resize_start_child(true);
        content_paned.set_shrink_start_child(false);
        content_paned.set_resize_end_child(false);
        content_paned.set_shrink_end_child(false);
        right_vbox.append(&content_paned);
        right_vbox.append(&chrome.pathbar_box);
        right_vbox.append(&chrome.statusbar_box);
        right_vbox.append(&chrome.pickerbar_box);

        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_start_child(Some(sidebar.widget()));
        paned.set_end_child(Some(&right_vbox));
        paned.set_position(244);
        paned.set_shrink_start_child(false);
        paned.set_resize_start_child(false);
        paned.set_shrink_end_child(false);
        paned.set_wide_handle(false);
        window.set_content(Some(&paned));

        let inner = Rc::new(WindowInner {
            app: app.clone(),
            window: window.clone(),
            picker_mode: opts.picker_mode,
            picker_title_override: opts.title.clone(),
            picker_exit_code,
            picker_finished: Cell::new(false),
            is_smoke_test: opts.smoke_test,
            prefs,
            tags,
            preview_cache,
            undo_stack: RefCell::new(UndoStack::new()),
            internal_clipboard: RefCell::new(None),
            tabs: RefCell::new(init_tabs),
            active_tab_idx: Cell::new(0),
            next_tab_id: Cell::new(next_id),
            sidebar,
            chrome,
            view,
            content_paned: content_paned.clone(),
            terminal_pane,
            terminal_visible: Cell::new(false),
            terminal_height: Cell::new(prefs_val.terminal_height.max(MIN_TERMINAL_HEIGHT)),
            terminal_pos_guard: Cell::new(false),
            last_terminal_cwd: RefCell::new(None),
            next_op_id: Cell::new(1),
            actions: RefCell::new(None),
            quicklook: RefCell::new(None),
            show_tab_bar: Cell::new(false),
            search_debounce: Rc::new(RefCell::new(None)),
            active_watcher: RefCell::new(None),
            watcher_timer_running: Cell::new(false),
            op_running: Cell::new(false),
            op_cancel: RefCell::new(None),
            context_popover: Rc::new(RefCell::new(None)),
        });
        *inner_slot.borrow_mut() = Some(Rc::clone(&inner));

        // Keep WindowInner alive while the GTK window exists (needed e.g. for File -> New Window)
        let keep_alive = Rc::new(RefCell::new(Some(Rc::clone(&inner))));
        window.connect_destroy(move |_| {
            keep_alive.borrow_mut().take();
        });

        // Register window actions
        let actions = register_window_actions(&window, inner.build_action_handlers());
        *inner.actions.borrow_mut() = Some(actions);
        if app.accels_for_action("win.toggle-tabbar").is_empty() {
            app.set_accels_for_action("win.toggle-tabbar", &["<Ctrl><Shift>t"]);
        }

        // Ctrl+Scroll zooms icon size in Icons view
        {
            let scroll_ctrl =
                gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            scroll_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
            let iw = Rc::downgrade(&inner);
            scroll_ctrl.connect_scroll(move |ctrl, _dx, dy| {
                let Some(i) = iw.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let state = ctrl.current_event_state();
                if state.contains(gdk::ModifierType::CONTROL_MASK)
                    && i.view.mode() == ViewMode::Icons
                {
                    let delta = if dy < 0.0 {
                        8
                    } else if dy > 0.0 {
                        -8
                    } else {
                        0
                    };
                    if delta != 0 {
                        i.adjust_icon_size(delta);
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
            inner.view.widget().add_controller(scroll_ctrl);
        }

        // Track user drags on the vertical paned divider so terminal height persists.
        {
            let iw = Rc::downgrade(&inner);
            content_paned.connect_position_notify(move |p| {
                let Some(inner) = iw.upgrade() else {
                    return;
                };
                if !inner.terminal_visible.get() || inner.terminal_pos_guard.get() {
                    return;
                }
                let total_h = p.height();
                if total_h >= MIN_TERMINAL_HEIGHT + MIN_FILES_HEIGHT {
                    let h = clamp_terminal_height(total_h - p.position(), total_h);
                    inner.terminal_height.set(h);
                    inner.prefs.borrow_mut().terminal_height = h;
                }
            });
        }

        // Capture-phase Ctrl+` shortcut toggles the embedded terminal even when focused.
        {
            let cap = gtk::EventControllerKey::new();
            cap.set_propagation_phase(gtk::PropagationPhase::Capture);
            let iw = Rc::downgrade(&inner);
            cap.connect_key_pressed(move |_, key, _, mods| {
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                let alt = mods.contains(gdk::ModifierType::ALT_MASK);
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                if ctrl && !alt && !shift && key == gdk::Key::grave {
                    if let Some(i) = iw.upgrade() {
                        i.toggle_terminal();
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
            window.add_controller(cap);
        }

        // Keyboard controller for window-level keys not suited for global accels
        inner.attach_key_controller();

        // Save window geometry & handle picker cancel on close
        {
            let iw = Rc::downgrade(&inner);
            window.connect_close_request(move |w| {
                let Some(inner) = iw.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if let Some(ref ql) = *inner.quicklook.borrow() {
                    ql.close();
                }
                if !inner.is_smoke_test && inner.picker_mode == PickerMode::None {
                    let (width, height) = (w.width(), w.height());
                    if width >= 400 && height >= 300 {
                        let mut p = inner.prefs.borrow_mut();
                        p.window_width = width;
                        p.window_height = height;
                        p.show_terminal = inner.terminal_visible.get();
                        p.terminal_height = inner.terminal_height.get().max(MIN_TERMINAL_HEIGHT);
                        let _ = p.save();
                    }
                }
                if inner.picker_mode != PickerMode::None && !inner.picker_finished.get() {
                    inner.picker_exit_code.set(1);
                    inner.picker_finished.set(true);
                }
                inner.terminal_pane.terminate();
                *inner.active_watcher.borrow_mut() = None;
                glib::Propagation::Proceed
            });
        }

        // Apply initial prefs & load first tab
        inner.apply_prefs_to_ui();
        inner.refresh_chrome_for_active_tab();
        inner.load_active_tab(false);

        if prefs_val.show_terminal && opts.picker_mode == PickerMode::None && !opts.smoke_test {
            let iw = Rc::downgrade(&inner);
            glib::idle_add_local_once(move || {
                if let Some(i) = iw.upgrade() {
                    i.set_terminal_visible(true);
                }
            });
        }

        if let Some(ref prop) = opts.properties_path {
            let prop_path = prop.clone();
            let iw = Rc::downgrade(&inner);
            glib::idle_add_local_once(move || {
                if let Some(i) = iw.upgrade() {
                    i.open_get_info_for(vec![prop_path]);
                }
            });
        }

        if !opts.smoke_test && !opts.is_picker() {
            let pending_remote: Vec<String> = opts
                .targets
                .iter()
                .filter(|t| is_remote_non_trash_uri(t) && gio::File::for_uri(t).path().is_none())
                .cloned()
                .collect();
            if !pending_remote.is_empty() {
                let iw = Rc::downgrade(&inner);
                glib::idle_add_local_once(move || {
                    if let Some(i) = iw.upgrade() {
                        for url in pending_remote {
                            i.mount_and_open_remote_uri(url);
                        }
                    }
                });
            }
        }

        Self { window, inner }
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn widget(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    pub fn open_paths_in_tabs(&self, targets: Vec<String>, select_path: Option<PathBuf>) {
        if let Some(sel) = select_path {
            let parent = sel
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("/"));
            self.inner.open_new_tab_at(parent, None, Some(sel));
            return;
        }
        for t in targets {
            if is_remote_non_trash_uri(&t) && gio::File::for_uri(&t).path().is_none() {
                self.inner.mount_and_open_remote_uri(t);
            } else if let Some((dir, sel)) = resolve_target_path(&t) {
                self.inner.open_new_tab_at(dir, None, sel);
            }
        }
        self.window.present();
    }
}

impl WindowInner {
    fn build_action_handlers(self: &Rc<Self>) -> WindowActionHandlers {
        let w = |f: fn(&Rc<WindowInner>)| -> Rc<dyn Fn()> {
            let iw = Rc::downgrade(self);
            Rc::new(move || {
                if let Some(inner) = iw.upgrade() {
                    f(&inner);
                }
            })
        };

        WindowActionHandlers {
            on_new_tab: w(|i| i.cmd_new_tab()),
            on_close_tab: w(|i| i.cmd_close_active_tab()),
            on_next_tab: w(|i| i.step_tab(1)),
            on_prev_tab: w(|i| i.step_tab(-1)),
            on_new_window: w(|i| i.cmd_new_window()),
            on_new_folder: w(|i| i.cmd_new_folder()),
            on_open: w(|i| i.cmd_open_selected()),
            on_open_with: w(|i| i.cmd_open_with()),
            on_quick_look: w(|i| i.cmd_toggle_quicklook()),
            on_airdrop: w(|i| i.cmd_airdrop()),
            on_compress: w(|i| i.cmd_compress()),
            on_extract_here: w(|i| i.cmd_extract_here()),
            on_extract_to_subfolder: w(|i| i.cmd_extract_to_subfolder()),
            on_extract_to: w(|i| i.cmd_extract_to()),
            on_copy: w(|i| i.cmd_copy(ClipboardMode::Copy)),
            on_copy_path: w(|i| i.cmd_copy_path()),
            on_cut: w(|i| i.cmd_copy(ClipboardMode::Cut)),
            on_paste: w(|i| i.cmd_paste()),
            on_duplicate: w(|i| i.cmd_duplicate()),
            on_rename: w(|i| i.cmd_rename()),
            on_move_to_trash: w(|i| i.cmd_move_to_trash()),
            on_delete_immediately: w(|i| i.cmd_delete_immediately()),
            on_restore: w(|i| i.cmd_restore()),
            on_empty_trash: w(|i| i.cmd_empty_trash()),
            on_get_info: w(|i| i.cmd_get_info()),
            on_add_to_favorites: w(|i| i.cmd_add_to_favorites()),
            on_open_in_terminal: w(|i| i.cmd_open_in_terminal()),
            on_show_in_enclosing: w(|i| i.cmd_show_in_enclosing()),
            on_undo: w(|i| i.cmd_undo()),
            on_redo: w(|i| i.cmd_redo()),
            on_select_all: w(|i| i.view.select_all()),
            on_find: w(|i| i.chrome.set_search_open(true, true)),
            on_set_view_mode: {
                let iw = Rc::downgrade(self);
                Rc::new(move |mode| {
                    if let Some(i) = iw.upgrade() {
                        i.set_view_mode(mode);
                    }
                })
            },
            on_set_sort_key: {
                let iw = Rc::downgrade(self);
                Rc::new(move |key| {
                    if let Some(i) = iw.upgrade() {
                        i.set_sort_key(key);
                    }
                })
            },
            on_toggle_sort_order: w(|i| i.toggle_sort_order()),
            on_toggle_folders_first: w(|i| i.toggle_folders_first()),
            on_toggle_hidden: w(|i| i.toggle_hidden()),
            on_toggle_sidebar: w(|i| i.toggle_sidebar()),
            on_toggle_preview: w(|i| {
                let next = !i.prefs.borrow().show_preview_pane;
                i.set_preview_pane_visible(next);
            }),
            on_toggle_pathbar: w(|i| i.toggle_pathbar()),
            on_toggle_statusbar: w(|i| i.toggle_statusbar()),
            on_toggle_tabbar: w(|i| {
                i.show_tab_bar.set(!i.show_tab_bar.get());
                i.refresh_tabbar();
                i.sync_menu_states();
            }),
            on_toggle_terminal: w(|i| i.toggle_terminal()),
            on_view_options: w(|i| i.cmd_view_options()),
            on_preferences: w(|i| i.cmd_preferences()),
            on_refresh: w(|i| i.load_active_tab(true)),
            on_zoom_in: w(|i| i.adjust_icon_size(8)),
            on_zoom_out: w(|i| i.adjust_icon_size(-8)),
            on_go_back: w(|i| i.go_back()),
            on_go_forward: w(|i| i.go_forward()),
            on_go_enclosing: w(|i| i.go_enclosing()),
            on_go_home: w(|i| i.navigate_to(user_dirs().home, None, true)),
            on_go_desktop: w(|i| i.navigate_to(user_dirs().desktop, None, true)),
            on_go_documents: w(|i| i.navigate_to(user_dirs().documents, None, true)),
            on_go_downloads: w(|i| i.navigate_to(user_dirs().downloads, None, true)),
            on_go_applications: w(|i| {
                if let Err(e) = launch_spotlight() {
                    dialogs::show_error_dialog(
                        Some(i.window.upcast_ref()),
                        &tr("Cannot open"),
                        &e.to_string(),
                    );
                }
            }),
            on_go_to_folder: w(|i| i.cmd_go_to_folder()),
            on_connect_server: w(|i| i.cmd_connect_server()),
            on_toggle_tag: {
                let iw = Rc::downgrade(self);
                Rc::new(move |tag| {
                    if let Some(i) = iw.upgrade() {
                        i.cmd_toggle_tag(&tag);
                    }
                })
            },
            on_clear_tags: w(|i| i.cmd_clear_tags()),
            on_run_script: {
                let iw = Rc::downgrade(self);
                Rc::new(move |script| {
                    if let Some(i) = iw.upgrade() {
                        i.cmd_run_script(&script);
                    }
                })
            },
        }
    }

    fn attach_key_controller(self: &Rc<Self>) {
        let key_ctrl = gtk::EventControllerKey::new();
        let iw = Rc::downgrade(self);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let Some(i) = iw.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let alt = mods.contains(gdk::ModifierType::ALT_MASK);

            if ctrl && key == gdk::Key::Tab && !shift {
                i.step_tab(1);
                return glib::Propagation::Stop;
            }
            if ctrl && shift && (key == gdk::Key::Tab || key == gdk::Key::ISO_Left_Tab) {
                i.step_tab(-1);
                return glib::Propagation::Stop;
            }
            if ctrl && !alt && (key == gdk::Key::plus || key == gdk::Key::equal || key == gdk::Key::KP_Add) {
                i.adjust_icon_size(8);
                return glib::Propagation::Stop;
            }
            if ctrl && !alt && (key == gdk::Key::minus || key == gdk::Key::KP_Subtract) {
                i.adjust_icon_size(-8);
                return glib::Propagation::Stop;
            }

            if is_text_input_focused(&i.window) {
                if key == gdk::Key::Escape && i.chrome.is_search_open() {
                    i.chrome.set_search_open(false, false);
                    i.close_search();
                    i.view.focus_active();
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }

            if ctrl && !alt && !shift && (key == gdk::Key::e || key == gdk::Key::E) {
                i.eject_current_device();
                return glib::Propagation::Stop;
            }

            match key {
                gdk::Key::F4 if !ctrl && !alt && !shift => {
                    i.toggle_terminal();
                    glib::Propagation::Stop
                }
                gdk::Key::space if !ctrl && !alt && !shift && !is_button_focused(&i.window) => {
                    i.cmd_toggle_quicklook();
                    glib::Propagation::Stop
                }
                gdk::Key::Delete | gdk::Key::KP_Delete => {
                    if ctrl && shift {
                        i.cmd_empty_trash();
                    } else if ctrl || shift {
                        i.cmd_delete_immediately();
                    } else {
                        i.cmd_move_to_trash();
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::BackSpace => {
                    if ctrl {
                        i.cmd_move_to_trash();
                        glib::Propagation::Stop
                    } else if !alt && !shift {
                        i.go_back();
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                gdk::Key::Escape => {
                    if i.chrome.is_search_open() {
                        i.chrome.set_search_open(false, false);
                        i.close_search();
                        glib::Propagation::Stop
                    } else if !i.view.selected_paths().is_empty() {
                        i.view.set_selected_paths(&[]);
                        glib::Propagation::Stop
                    } else if i.picker_mode != PickerMode::None {
                        i.finish_picker_cancel();
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.window.add_controller(key_ctrl);
    }

    fn active_tab_location(&self) -> PathBuf {
        let tabs = self.tabs.borrow();
        let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
        tabs.get(idx)
            .map(|t| t.location.clone())
            .unwrap_or_else(|| user_dirs().home)
    }

    fn active_operation_dir(&self) -> PathBuf {
        self.view
            .active_directory()
            .unwrap_or_else(|| self.active_tab_location())
    }

    fn active_tab_in_trash(&self) -> bool {
        is_in_trash(&self.active_tab_location())
    }

    fn navigate_to(
        self: &Rc<Self>,
        target: PathBuf,
        sidebar_row_id: Option<String>,
        record_history: bool,
    ) {
        let cur_idx = self.active_tab_idx.get();
        {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(cur_idx) else {
                return;
            };
            if tab.location == target && !tab.search_active {
                if let Some(rid) = sidebar_row_id {
                    tab.sidebar_row_id = Some(rid);
                }
                drop(tabs);
                self.sync_sidebar_selection();
                return;
            }
            if record_history {
                let prev = (tab.location.clone(), tab.sidebar_row_id.clone());
                tab.history_back.push(prev);
                tab.history_forward.clear();
            }
            tab.location = target;
            tab.sidebar_row_id = sidebar_row_id;
            tab.selected_paths.clear();
            tab.pending_select_paths.clear();
            tab.search_query.clear();
            tab.search_active = false;
            if let Some(cancel) = tab.search_cancel.take() {
                cancel.store(true, Ordering::Relaxed);
            }
        }

        self.chrome.set_search_open(false, false);
        self.refresh_chrome_for_active_tab();
        self.load_active_tab(false);
    }

    fn open_trash_location(self: &Rc<Self>, trash_dir: PathBuf) {
        let _ = std::fs::create_dir_all(&trash_dir);
        let rid = Some(trash_dir.display().to_string());
        self.navigate_to(trash_dir, rid, true);
    }

    fn go_back(self: &Rc<Self>) {
        let cur_idx = self.active_tab_idx.get();
        let popped = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(cur_idx) else {
                return;
            };
            if let Some((prev_loc, prev_row)) = tab.history_back.pop() {
                tab.history_forward
                    .push((tab.location.clone(), tab.sidebar_row_id.clone()));
                tab.location = prev_loc;
                tab.sidebar_row_id = prev_row;
                tab.selected_paths.clear();
                tab.search_query.clear();
                tab.search_active = false;
                if let Some(cancel) = tab.search_cancel.take() {
                    cancel.store(true, Ordering::Relaxed);
                }
                true
            } else {
                false
            }
        };
        if popped {
            self.chrome.set_search_open(false, false);
            self.refresh_chrome_for_active_tab();
            self.load_active_tab(false);
        }
    }

    fn go_forward(self: &Rc<Self>) {
        let cur_idx = self.active_tab_idx.get();
        let popped = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(cur_idx) else {
                return;
            };
            if let Some((next_loc, next_row)) = tab.history_forward.pop() {
                tab.history_back
                    .push((tab.location.clone(), tab.sidebar_row_id.clone()));
                tab.location = next_loc;
                tab.sidebar_row_id = next_row;
                tab.selected_paths.clear();
                tab.search_query.clear();
                tab.search_active = false;
                if let Some(cancel) = tab.search_cancel.take() {
                    cancel.store(true, Ordering::Relaxed);
                }
                true
            } else {
                false
            }
        };
        if popped {
            self.chrome.set_search_open(false, false);
            self.refresh_chrome_for_active_tab();
            self.load_active_tab(false);
        }
    }

    fn go_enclosing(self: &Rc<Self>) {
        let loc = self.active_tab_location();
        if is_virtual_path(&loc) {
            return;
        }
        if let Some(parent) = loc.parent() {
            if parent != loc {
                let sel = loc.clone();
                let cur_idx = self.active_tab_idx.get();
                if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
                    tab.history_back
                        .push((tab.location.clone(), tab.sidebar_row_id.clone()));
                    tab.history_forward.clear();
                    tab.location = parent.to_path_buf();
                    tab.sidebar_row_id = None;
                    tab.pending_select_paths = vec![sel];
                    tab.selected_paths.clear();
                    tab.search_query.clear();
                    tab.search_active = false;
                }
                self.chrome.set_search_open(false, false);
                self.refresh_chrome_for_active_tab();
                self.load_active_tab(false);
            }
        }
    }

    fn open_new_tab_at(
        self: &Rc<Self>,
        location: PathBuf,
        sidebar_row_id: Option<String>,
        select_item: Option<PathBuf>,
    ) {
        let tab_id = self.next_tab_id.get();
        self.next_tab_id.set(tab_id + 1);
        let search_contents = self.prefs.borrow().search_contents_default;
        let new_idx = {
            let mut tabs = self.tabs.borrow_mut();
            tabs.push(TabState {
                id: tab_id,
                location,
                history_back: Vec::new(),
                history_forward: Vec::new(),
                sidebar_row_id,
                entries: Vec::new(),
                selected_paths: Vec::new(),
                pending_select_paths: select_item.into_iter().collect(),
                search_query: String::new(),
                search_contents,
                search_active: false,
                load_gen: 0,
                search_cancel: None,
                free_bytes: None,
            });
            tabs.len() - 1
        };
        self.active_tab_idx.set(new_idx);
        self.chrome.set_search_open(false, false);
        self.refresh_chrome_for_active_tab();
        self.load_active_tab(false);
    }

    fn cmd_new_tab(self: &Rc<Self>) {
        let loc = self.active_tab_location();
        self.open_new_tab_at(loc, None, None);
    }

    fn cmd_close_active_tab(self: &Rc<Self>) {
        let tabs_len = self.tabs.borrow().len();
        if tabs_len <= 1 {
            self.window.close();
            return;
        }
        let idx = self.active_tab_idx.get();
        let tab_id = self.tabs.borrow().get(idx).map(|t| t.id);
        if let Some(id) = tab_id {
            self.close_tab_id(id);
        }
    }

    fn close_tab_id(self: &Rc<Self>, tab_id: u64) {
        let mut tabs = self.tabs.borrow_mut();
        if tabs.len() <= 1 {
            drop(tabs);
            self.window.close();
            return;
        }
        let Some(pos) = tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let removed = tabs.remove(pos);
        if let Some(cancel) = removed.search_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        let cur = self.active_tab_idx.get();
        let next_idx = if cur == pos {
            pos.min(tabs.len() - 1)
        } else if cur > pos {
            cur - 1
        } else {
            cur
        };
        self.active_tab_idx.set(next_idx);
        let need_reload = cur == pos;
        drop(tabs);

        self.refresh_chrome_for_active_tab();
        if need_reload {
            self.present_active_tab_cached_entries();
            self.load_active_tab(true);
        }
    }

    fn switch_to_tab_id(self: &Rc<Self>, tab_id: u64) {
        let pos = {
            let tabs = self.tabs.borrow();
            tabs.iter().position(|t| t.id == tab_id)
        };
        let Some(pos) = pos else {
            return;
        };
        if pos == self.active_tab_idx.get() {
            return;
        }
        self.active_tab_idx.set(pos);
        self.refresh_chrome_for_active_tab();
        self.present_active_tab_cached_entries();
        self.load_active_tab(true);
    }

    fn step_tab(self: &Rc<Self>, delta: isize) {
        let len = self.tabs.borrow().len();
        if len <= 1 {
            return;
        }
        let cur = self.active_tab_idx.get() as isize;
        let next = (cur + delta).rem_euclid(len as isize) as usize;
        if let Some(id) = self.tabs.borrow().get(next).map(|t| t.id) {
            self.switch_to_tab_id(id);
        }
    }

    fn drop_files_onto_tab(
        self: &Rc<Self>,
        tab_id: u64,
        sources: Vec<PathBuf>,
        copy: bool,
    ) {
        let dest = {
            let tabs = self.tabs.borrow();
            tabs.iter().find(|t| t.id == tab_id).map(|t| t.location.clone())
        };
        let Some(dest) = dest else {
            return;
        };
        if is_virtual_path(&dest) {
            return;
        }
        if is_in_trash(&dest) {
            self.trash_paths_async(sources);
        } else {
            self.start_transfer_op(sources, dest, copy);
        }
    }

    fn present_active_tab_cached_entries(self: &Rc<Self>) {
        let (loc, entries, sel) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            let Some(tab) = tabs.get(idx) else {
                return;
            };
            (
                tab.location.clone(),
                tab.entries.clone(),
                tab.selected_paths.clone(),
            )
        };
        self.view.set_entries(&loc, entries, false);
        if !sel.is_empty() {
            self.view.set_selected_paths(&sel);
        }
        self.update_pathbar();
        self.update_contextual_toolbar_buttons();
        self.update_statusbar();
        self.sync_menu_states();
    }

    fn load_active_tab(self: &Rc<Self>, preserve_scroll: bool) {
        self.load_active_tab_inner(preserve_scroll, false);
    }

    fn load_active_tab_from_watcher(self: &Rc<Self>) {
        self.load_active_tab_inner(true, true);
    }

    fn load_active_tab_inner(self: &Rc<Self>, preserve_scroll: bool, from_watcher: bool) {
        let (tab_id, gen, location, search_active, search_query, search_contents) = {
            let mut tabs = self.tabs.borrow_mut();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            let Some(tab) = tabs.get_mut(idx) else {
                return;
            };
            tab.load_gen = tab.load_gen.wrapping_add(1);
            (
                tab.id,
                tab.load_gen,
                tab.location.clone(),
                tab.search_active,
                tab.search_query.clone(),
                tab.search_contents,
            )
        };

        if search_active && !search_query.trim().is_empty() {
            self.start_search_for_tab(tab_id, gen, location, search_query, search_contents);
            return;
        }

        let sort_opts = sort_options_from_prefs(&self.prefs.borrow());
        let mut tags_clone = self.tags.borrow().clone();
        let iw = Rc::downgrade(self);

        glib::spawn_future_local(async move {
            let loc_bg = location.clone();
            let result = gio::spawn_blocking(move || {
                let is_virt = is_virtual_path(&loc_bg);
                let free = if is_virt {
                    None
                } else {
                    filesystem_free_bytes(&loc_bg)
                };
                if !is_virt && loc_bg == user_trash_files_dir() && !loc_bg.exists() {
                    return Ok((Vec::new(), free));
                }
                let entries = list_directory(&loc_bg, &sort_opts, &mut tags_clone)?;
                Ok::<_, finder_model::ModelError>((entries, free))
            })
            .await;

            let Some(inner) = iw.upgrade() else {
                return;
            };

            let Ok(load_res) = result else {
                return;
            };

            let (entries, free_bytes, err_msg) = match load_res {
                Ok((e, f)) => (e, f, None),
                Err(err) => (Vec::new(), None, Some(err.to_string())),
            };

            let (is_active, prev_paths) = {
                let mut tabs = inner.tabs.borrow_mut();
                let Some(pos) = tabs.iter().position(|t| t.id == tab_id) else {
                    return;
                };
                if tabs[pos].load_gen != gen || tabs[pos].search_active {
                    return;
                }
                let prev: BTreeSet<PathBuf> = if from_watcher && tabs[pos].location == location {
                    tabs[pos].entries.iter().map(|e| e.path.clone()).collect()
                } else {
                    BTreeSet::new()
                };
                let had_prev = from_watcher && tabs[pos].location == location && !tabs[pos].entries.is_empty();
                tabs[pos].entries = entries.clone();
                tabs[pos].free_bytes = free_bytes;
                (pos == inner.active_tab_idx.get(), had_prev.then_some(prev))
            };

            if is_active {
                if let Some(old_set) = prev_paths {
                    let new_set: BTreeSet<PathBuf> =
                        entries.iter().map(|e| e.path.clone()).collect();
                    let created: Vec<PathBuf> = new_set.difference(&old_set).cloned().collect();
                    let removed: Vec<PathBuf> = old_set.difference(&new_set).cloned().collect();
                    if !created.is_empty() || !removed.is_empty() {
                        inner.terminal_pane.log_fs_change(&created, &removed);
                    }
                }
                inner.view.set_entries(&location, entries, preserve_scroll);
                let pending = {
                    let mut tabs = inner.tabs.borrow_mut();
                    let idx = inner.active_tab_idx.get();
                    tabs.get_mut(idx)
                        .map(|t| std::mem::take(&mut t.pending_select_paths))
                        .unwrap_or_default()
                };
                if !pending.is_empty() {
                    {
                        let mut tabs = inner.tabs.borrow_mut();
                        let idx = inner.active_tab_idx.get();
                        if let Some(tab) = tabs.get_mut(idx) {
                            tab.selected_paths = pending.clone();
                        }
                    }
                    inner.view.set_selected_paths(&pending);
                }
                inner.update_pathbar();
                inner.update_contextual_toolbar_buttons();
                if let Some(msg) = err_msg {
                    inner
                        .chrome
                        .set_statusbar_text(&msg, inner.prefs.borrow().show_status_bar);
                } else {
                    inner.update_statusbar();
                }
                inner.sync_menu_states();
                inner.update_watcher_for_active_tab();
            }
        });
    }

    fn handle_search_input(self: &Rc<Self>, query: String, contents: bool) {
        if let Some(src_id) = self.search_debounce.borrow_mut().take() {
            src_id.remove();
        }
        let cur_idx = self.active_tab_idx.get();
        let (tab_id, location) = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(cur_idx) else {
                return;
            };
            tab.search_query = query.clone();
            tab.search_contents = contents;
            if let Some(prev) = tab.search_cancel.take() {
                prev.store(true, Ordering::Relaxed);
            }
            if query.trim().is_empty() {
                tab.search_active = false;
                let loc = tab.location.clone();
                drop(tabs);
                self.load_active_tab(false);
                self.refresh_chrome_for_active_tab();
                let _ = loc;
                return;
            }
            tab.search_active = true;
            (tab.id, tab.location.clone())
        };

        self.refresh_chrome_for_active_tab();

        let iw = Rc::downgrade(self);
        let debounce_slot = Rc::clone(&self.search_debounce);
        let id = glib::timeout_add_local_once(Duration::from_millis(100), move || {
            *debounce_slot.borrow_mut() = None;
            let Some(inner) = iw.upgrade() else {
                return;
            };
            let gen = {
                let mut tabs = inner.tabs.borrow_mut();
                let Some(tab) = tabs.iter_mut().find(|t| t.id == tab_id) else {
                    return;
                };
                tab.load_gen = tab.load_gen.wrapping_add(1);
                tab.load_gen
            };
            inner.start_search_for_tab(tab_id, gen, location, query, contents);
        });
        *self.search_debounce.borrow_mut() = Some(id);
    }

    fn close_search(self: &Rc<Self>) {
        if let Some(src_id) = self.search_debounce.borrow_mut().take() {
            src_id.remove();
        }
        let cur_idx = self.active_tab_idx.get();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
            if let Some(prev) = tab.search_cancel.take() {
                prev.store(true, Ordering::Relaxed);
            }
            tab.search_query.clear();
            tab.search_active = false;
        }
        self.refresh_chrome_for_active_tab();
        self.load_active_tab(false);
    }

    fn start_search_for_tab(
        self: &Rc<Self>,
        tab_id: u64,
        gen: u64,
        location: PathBuf,
        query: String,
        search_contents: bool,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.iter_mut().find(|t| t.id == tab_id) else {
                return;
            };
            if let Some(prev) = tab.search_cancel.replace(Arc::clone(&cancel)) {
                prev.store(true, Ordering::Relaxed);
            }
        }

        let sort_opts = sort_options_from_prefs(&self.prefs.borrow());
        let mut tags_clone = self.tags.borrow().clone();
        let iw = Rc::downgrade(self);

        glib::spawn_future_local(async move {
            let loc_bg = location.clone();
            let q_bg = query.clone();
            let cancel_bg = Arc::clone(&cancel);
            let entries = gio::spawn_blocking(move || {
                let mut results = if is_virtual_path(&loc_bg) {
                    let needle = q_bg.to_lowercase();
                    list_directory(&loc_bg, &sort_opts, &mut tags_clone)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|e| e.name.to_lowercase().contains(&needle))
                        .collect()
                } else {
                    let sq = SearchQuery {
                        root: loc_bg,
                        query: q_bg,
                        search_contents,
                        recursive: true,
                        include_hidden: sort_opts.show_hidden,
                        max_results: 500,
                        cancel: cancel_bg,
                    };
                    search_files(&sq)
                };
                sort_entries(&mut results, &sort_opts);
                results
            })
            .await
            .unwrap_or_default();

            if cancel.load(Ordering::Relaxed) {
                return;
            }

            let Some(inner) = iw.upgrade() else {
                return;
            };
            let is_active = {
                let mut tabs = inner.tabs.borrow_mut();
                let Some(pos) = tabs.iter().position(|t| t.id == tab_id) else {
                    return;
                };
                if tabs[pos].load_gen != gen || !tabs[pos].search_active {
                    return;
                }
                tabs[pos].entries = entries.clone();
                tabs[pos].free_bytes = None;
                pos == inner.active_tab_idx.get()
            };

            if is_active {
                inner.view.set_entries(&location, entries, false);
                inner.update_statusbar();
                inner.sync_menu_states();
                inner.update_watcher_for_active_tab();
            }
        });
    }

    fn update_watcher_for_active_tab(self: &Rc<Self>) {
        let (loc, search_active) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            tabs.get(idx)
                .map(|t| (t.location.clone(), t.search_active))
                .unwrap_or_else(|| (user_dirs().home, false))
        };

        if search_active || is_virtual_path(&loc) || !loc.is_dir() {
            *self.active_watcher.borrow_mut() = None;
            return;
        }

        if let Some((ref watched_path, _, _)) = *self.active_watcher.borrow() {
            if watched_path == &loc {
                return;
            }
        }

        *self.active_watcher.borrow_mut() = DirWatcher::start(&loc)
            .ok()
            .map(|(w, rx)| (loc, w, rx));

        if !self.watcher_timer_running.get() {
            self.watcher_timer_running.set(true);
            let iw = Rc::downgrade(self);
            glib::timeout_add_local(Duration::from_millis(120), move || {
                let Some(inner) = iw.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let mut changed = false;
                if let Some((_, _, ref rx)) = *inner.active_watcher.borrow() {
                    while rx.try_recv().is_ok() {
                        changed = true;
                    }
                } else {
                    inner.watcher_timer_running.set(false);
                    return glib::ControlFlow::Break;
                }
                if changed && !inner.op_running.get() {
                    inner.load_active_tab_from_watcher();
                }
                glib::ControlFlow::Continue
            });
        }
    }

    fn refresh_chrome_for_active_tab(self: &Rc<Self>) {
        let (loc, can_back, can_forward, row_id, search_active, search_query, search_contents) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            let Some(tab) = tabs.get(idx) else {
                return;
            };
            (
                tab.location.clone(),
                !tab.history_back.is_empty(),
                !tab.history_forward.is_empty(),
                tab.sidebar_row_id.clone(),
                tab.search_active,
                tab.search_query.clone(),
                tab.search_contents,
            )
        };

        let folder_title = if search_active && !search_query.trim().is_empty() {
            format!("{}\"{}\"", tr("Searching for "), search_query)
        } else {
            location_display_title(&loc)
        };
        let win_title = self
            .picker_title_override
            .clone()
            .unwrap_or_else(|| match self.picker_mode {
                PickerMode::None => folder_title.clone(),
                PickerMode::ChooseFile => tr("Open").into_owned(),
                PickerMode::ChooseFiles => tr("Open").into_owned(),
                PickerMode::ChooseFolder | PickerMode::ChooseFolders => tr("Choose").into_owned(),
                PickerMode::SaveFile => tr("Save").into_owned(),
            });

        self.window.set_title(Some(&win_title));
        self.chrome.set_title(&folder_title);
        self.chrome.set_nav_sensitivity(can_back, can_forward);
        self.chrome
            .set_search_state(search_active, &search_query, search_contents);
        self.update_pathbar();
        self.update_contextual_toolbar_buttons();
        self.refresh_tabbar();

        let matched = self.sidebar.sync_selection(&loc, row_id.as_deref());
        let cur_idx = self.active_tab_idx.get();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
            tab.sidebar_row_id = matched;
        }
        self.sync_menu_states();
        self.sync_terminal_cwd_to_active_tab();
    }

    fn update_pathbar(&self) {
        let (loc, selected, entries, search_active) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            tabs.get(idx)
                .map(|t| {
                    (
                        t.location.clone(),
                        t.selected_paths.clone(),
                        t.entries.clone(),
                        t.search_active,
                    )
                })
                .unwrap_or_else(|| (user_dirs().home, Vec::new(), Vec::new(), false))
        };
        let selected_entry = if !search_active && selected.len() == 1 {
            entries
                .iter()
                .find(|e| e.path == selected[0])
                .cloned()
                .or_else(|| {
                    self.view
                        .primary_entry()
                        .filter(|e| e.path == selected[0])
                })
        } else {
            None
        };
        let tag_hex = selected_entry.as_ref().and_then(|entry| {
            let mut mgr = self.tags.borrow_mut();
            let tags = mgr.tags_for(&entry.path);
            tags.first().map(|t| mgr.color_for_tag(t).to_string())
        });
        self.chrome.set_pathbar(
            &loc,
            selected_entry.as_ref(),
            tag_hex.as_deref(),
            self.prefs.borrow().show_path_bar,
        );
    }

    fn active_ejectable_device(&self) -> Option<VolumeDevice> {
        let loc = self.active_tab_location();
        if is_virtual_path(&loc) {
            return None;
        }
        let volumes = self.sidebar.volumes();
        let mut best: Option<VolumeDevice> = None;
        let mut best_len = 0usize;
        for dev in volumes {
            if !dev.is_mounted || !(dev.is_removable || dev.is_ejectable) {
                continue;
            }
            if let Some(ref mp) = dev.mount_point {
                if loc.starts_with(mp) {
                    let len = mp.as_os_str().len();
                    if len >= best_len {
                        best_len = len;
                        best = Some(dev);
                    }
                }
            }
        }
        best
    }

    fn eject_current_device(self: &Rc<Self>) {
        if let Some(dev) = self.active_ejectable_device() {
            self.eject_device_async(dev);
        }
    }

    fn update_contextual_toolbar_buttons(&self) {
        let (loc, has_items, search_active) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            tabs.get(idx)
                .map(|t| (t.location.clone(), !t.entries.is_empty(), t.search_active))
                .unwrap_or_else(|| (user_dirs().home, false, false))
        };
        self.chrome
            .set_trash_state(is_in_trash(&loc) && !search_active, has_items);
        if search_active {
            self.chrome.set_eject_visible(false, None);
        } else if let Some(dev) = self.active_ejectable_device() {
            self.chrome.set_eject_visible(true, Some(&dev.name));
        } else {
            self.chrome.set_eject_visible(false, None);
        }
    }

    fn sync_sidebar_selection(&self) {
        let (loc, row_id) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            tabs.get(idx)
                .map(|t| (t.location.clone(), t.sidebar_row_id.clone()))
                .unwrap_or_else(|| (user_dirs().home, None))
        };
        let matched = self.sidebar.sync_selection(&loc, row_id.as_deref());
        let cur_idx = self.active_tab_idx.get();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
            tab.sidebar_row_id = matched;
        }
    }

    fn refresh_tabbar(&self) {
        let tabs = self.tabs.borrow();
        let active_idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
        let infos: Vec<TabHeaderInfo> = tabs
            .iter()
            .enumerate()
            .map(|(i, t)| TabHeaderInfo {
                id: t.id,
                title: if t.search_active && !t.search_query.trim().is_empty() {
                    format!("{} \"{}\"", tr("Search"), t.search_query)
                } else {
                    location_display_title(&t.location)
                },
                location: t.location.clone(),
                active: i == active_idx,
            })
            .collect();
        self.chrome.set_tabs(&infos, self.show_tab_bar.get());
    }

    fn update_statusbar(&self) {
        let (entries, selected, free_bytes, search_active) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            let Some(tab) = tabs.get(idx) else {
                return;
            };
            (
                tab.entries.clone(),
                tab.selected_paths.clone(),
                tab.free_bytes,
                tab.search_active,
            )
        };

        let text = if !selected.is_empty() {
            let total_bytes: u64 = entries
                .iter()
                .filter(|e| !e.is_dir && selected.contains(&e.path))
                .map(|e| e.size)
                .sum();
            format_selected_count(selected.len(), total_bytes)
        } else if search_active {
            format_item_count(entries.len())
        } else {
            format_items_and_free(entries.len(), free_bytes)
        };

        self.chrome
            .set_statusbar_text(&text, self.prefs.borrow().show_status_bar);
    }

    fn apply_prefs_to_ui(&self) {
        let prefs = self.prefs.borrow().clone();
        self.sidebar.widget().set_visible(prefs.show_sidebar);
        self.chrome.set_sidebar_visible(prefs.show_sidebar);
        self.chrome.set_view_mode(prefs.view_mode);
        self.chrome.set_icon_size(prefs.icon_size);
        self.view.set_mode(prefs.view_mode);
        self.view.set_icon_size(prefs.icon_size);
        self.view.set_sort_options(sort_options_from_prefs(&prefs));
        self.view.set_sort_indicator(prefs.sort_key, prefs.sort_order);
        self.view.set_preview_pane_visible(prefs.show_preview_pane);
        self.terminal_pane
            .set_sync_cwd_enabled(prefs.terminal_sync_cwd);
        self.chrome.set_terminal_active(self.terminal_visible.get());
        self.update_pathbar();
        self.update_contextual_toolbar_buttons();
        self.update_statusbar();
        self.sync_menu_states();
    }

    fn sync_menu_states(&self) {
        let Some(ref acts) = *self.actions.borrow() else {
            return;
        };
        let prefs = self.prefs.borrow().clone();
        let (loc, can_back, can_forward, search_active, selected) = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            let Some(tab) = tabs.get(idx) else {
                return;
            };
            (
                tab.location.clone(),
                !tab.history_back.is_empty(),
                !tab.history_forward.is_empty(),
                tab.search_active,
                tab.selected_paths.clone(),
            )
        };

        let in_trash = is_in_trash(&loc);
        let is_virt = is_virtual_path(&loc);
        let has_sel = !selected.is_empty();
        let single_sel = selected.len() == 1;
        let single_is_dir = single_sel && selected[0].is_dir();

        let undo = self.undo_stack.borrow();
        acts.undo.set_enabled(undo.can_undo());
        acts.redo.set_enabled(undo.can_redo());

        acts.go_back.set_enabled(can_back);
        acts.go_forward.set_enabled(can_forward);
        acts.go_enclosing
            .set_enabled(!is_virt && loc.parent().is_some_and(|p| p != loc));
        acts.new_folder
            .set_enabled(!is_virt && !in_trash && !search_active);

        acts.open.set_enabled(has_sel);
        acts.open_with.set_enabled(has_sel && !in_trash);
        acts.quick_look.set_enabled(has_sel);
        acts.airdrop.set_enabled(can_send_airdrop(&selected, in_trash));
        let all_archives = has_sel && !in_trash && selected.iter().all(|p| is_supported_archive(p));
        acts.compress.set_enabled(has_sel && !in_trash);
        acts.extract_here.set_enabled(all_archives);
        acts.extract_to_subfolder.set_enabled(all_archives);
        acts.extract_to.set_enabled(all_archives);
        acts.copy.set_enabled(has_sel && !in_trash);
        acts.copy_path.set_enabled(has_sel);
        acts.cut.set_enabled(has_sel && !in_trash);
        acts.paste.set_enabled(!is_virt && !in_trash && !search_active);
        acts.duplicate.set_enabled(has_sel && !in_trash);
        acts.rename.set_enabled(single_sel && !in_trash);
        acts.move_to_trash.set_enabled(has_sel);
        acts.delete_immediately.set_enabled(has_sel);
        acts.restore.set_enabled(has_sel && in_trash);
        acts.empty_trash.set_enabled(true);
        acts.get_info
            .set_enabled(has_sel || (!is_virt && !search_active));
        acts.add_to_favorites
            .set_enabled((single_is_dir && !in_trash) || (!has_sel && !is_virt && !in_trash && !search_active));
        acts.open_in_terminal.set_enabled(!is_virt || has_sel);
        acts.show_in_enclosing
            .set_enabled(single_sel && (is_virt || search_active));
        acts.toggle_tag.set_enabled(has_sel && !in_trash);
        acts.clear_tags.set_enabled(has_sel && !in_trash);

        acts.view_icons
            .set_state(&(prefs.view_mode == ViewMode::Icons).to_variant());
        acts.view_list
            .set_state(&(prefs.view_mode == ViewMode::List).to_variant());
        acts.view_columns
            .set_state(&(prefs.view_mode == ViewMode::Columns).to_variant());

        let sort_str = match prefs.sort_key {
            SortKey::Name => "name",
            SortKey::DateModified => "modified",
            SortKey::Size => "size",
            SortKey::Kind => "kind",
        };
        acts.sort_by.set_state(&sort_str.to_variant());
        acts.toggle_sort_order
            .set_state(&(prefs.sort_order == SortOrder::Descending).to_variant());
        acts.toggle_folders_first
            .set_state(&prefs.folders_first.to_variant());
        acts.toggle_hidden.set_state(&prefs.show_hidden.to_variant());
        acts.toggle_sidebar.set_state(&prefs.show_sidebar.to_variant());
        acts.toggle_preview
            .set_state(&prefs.show_preview_pane.to_variant());
        acts.toggle_pathbar
            .set_state(&prefs.show_path_bar.to_variant());
        acts.toggle_statusbar
            .set_state(&prefs.show_status_bar.to_variant());
        acts.toggle_tabbar
            .set_state(&self.show_tab_bar.get().to_variant());
        acts.toggle_terminal
            .set_state(&self.terminal_visible.get().to_variant());
        acts.toggle_terminal
            .set_enabled(self.picker_mode == PickerMode::None);

        if self.picker_mode != PickerMode::None {
            let can_confirm = match self.picker_mode {
                PickerMode::ChooseFile => single_sel && !selected[0].is_dir(),
                PickerMode::ChooseFiles => has_sel && selected.iter().all(|p| !p.is_dir()),
                PickerMode::ChooseFolder => {
                    (!has_sel && !is_virt) || (single_sel && selected[0].is_dir())
                }
                PickerMode::ChooseFolders => {
                    (!has_sel && !is_virt) || (has_sel && selected.iter().all(|p| p.is_dir()))
                }
                PickerMode::SaveFile => !is_virt && !in_trash,
                PickerMode::None => false,
            };
            self.chrome.set_picker_confirm_sensitive(can_confirm);
        }
    }

    fn handle_selection_changed(self: &Rc<Self>, paths: Vec<PathBuf>) {
        let cur_idx = self.active_tab_idx.get();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
            tab.selected_paths = paths.clone();
        }
        if self.picker_mode == PickerMode::SaveFile && paths.len() == 1 && !paths[0].is_dir() {
            // Do not overwrite user's filename unless explicitly desired, or keep current name
        }
        self.update_pathbar();
        self.update_contextual_toolbar_buttons();
        self.update_statusbar();
        self.sync_menu_states();

        if let Some(ref ql) = *self.quicklook.borrow() {
            if ql.is_visible() {
                if let Some((entry, idx, total)) = self.current_quicklook_target() {
                    ql.show_entry(&entry, idx, total);
                }
            }
        }
    }

    fn handle_item_activated(self: &Rc<Self>, path: PathBuf) {
        if self.picker_mode != PickerMode::None {
            if path.is_dir() {
                self.navigate_to(path, None, true);
                return;
            }
            match self.picker_mode {
                PickerMode::ChooseFile | PickerMode::ChooseFiles => {
                    self.emit_picker_paths(&[path]);
                }
                PickerMode::SaveFile => {
                    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                        self.finish_picker_confirm(Some(name.to_string()));
                    }
                }
                PickerMode::ChooseFolder | PickerMode::ChooseFolders | PickerMode::None => {}
            }
            return;
        }

        if self.active_tab_in_trash() {
            dialogs::show_error_dialog(
                Some(self.window.upcast_ref()),
                &tr("Trash"),
                &tr("To use this item, please drag it out of the Trash or select Put Back."),
            );
            return;
        }

        if path.is_dir() {
            self.navigate_to(path, None, true);
            return;
        }

        if is_auto_extract_archive(&path) {
            self.run_extract_async(vec![path], None, ExtractMode::Smart);
            return;
        }

        if let Err(err) = open_path_default(&path) {
            let err_msg = err.to_string();
            self.terminal_pane.log_instant_op(
                "open",
                &[path.to_string_lossy().into_owned()],
                Some(path),
                false,
                Some(&err_msg),
            );
            dialogs::show_error_dialog(
                Some(self.window.upcast_ref()),
                &tr("Cannot open"),
                &err_msg,
            );
        } else {
            self.terminal_pane.log_instant_op(
                "open",
                &[path.to_string_lossy().into_owned()],
                Some(path),
                true,
                None,
            );
        }
    }

    fn handle_context_menu(
        self: &Rc<Self>,
        paths: Vec<PathBuf>,
        x: f64,
        y: f64,
        anchor: gtk::Widget,
    ) {
        if let Some(prev) = self.context_popover.borrow_mut().take() {
            prev.popdown();
            if prev.parent().is_some() {
                prev.unparent();
            }
        }

        let effective_paths = if paths.is_empty() {
            Vec::new()
        } else {
            let cur_selected = self.view.selected_paths();
            if cur_selected.iter().any(|s| paths.contains(s)) {
                cur_selected
            } else {
                self.view.set_selected_paths(&paths);
                let cur_idx = self.active_tab_idx.get();
                if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
                    tab.selected_paths = paths.clone();
                }
                self.sync_menu_states();
                paths
            }
        };

        let loc = self.active_operation_dir();
        let search_active = {
            let tabs = self.tabs.borrow();
            let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
            tabs.get(idx).map(|t| t.search_active).unwrap_or(false)
        };

        let in_trash = is_in_trash(&loc);
        let is_virtual = is_virtual_path(&loc);
        let selected_is_dir = effective_paths.len() == 1 && effective_paths[0].is_dir();

        let (common_tags, has_any_tags, all_tags) = {
            let mut mgr = self.tags.borrow_mut();
            let (c, any) = common_and_any_tags(&mut mgr, &effective_paths);
            (c, any, mgr.all_tag_defs())
        };

        let clipboard = self.clipboard();
        let clipboard_has_files = self.internal_clipboard.borrow().is_some()
            || clipboard
                .formats()
                .contain_mime_type("x-special/gnome-copied-files")
            || clipboard.formats().contain_mime_type("text/uri-list");

        let state = ContextMenuState {
            selected: effective_paths,
            selected_is_dir,
            in_trash,
            is_virtual,
            is_search: search_active,
            can_paste: clipboard_has_files,
            scripts: if in_trash {
                Vec::new()
            } else {
                list_nautilus_scripts()
            },
            common_tags,
            has_any_tags,
            all_tags,
        };

        let iw_tag = Rc::downgrade(self);
        let on_toggle_tag: Rc<dyn Fn(String)> = Rc::new(move |tag_name| {
            if let Some(i) = iw_tag.upgrade() {
                i.cmd_toggle_tag(&tag_name);
            }
        });

        let iw_clear = Rc::downgrade(self);
        let on_clear_tags: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(i) = iw_clear.upgrade() {
                i.cmd_clear_tags();
            }
        });

        let stable_anchor = self.view.widget();
        let (menu_anchor, menu_x, menu_y) = if let Some(pt) =
            anchor.compute_point(stable_anchor, &gtk::graphene::Point::new(x as f32, y as f32))
        {
            (stable_anchor, pt.x() as f64, pt.y() as f64)
        } else {
            (&anchor, x, y)
        };
        let popover = menus::show_context_menu(
            menu_anchor,
            menu_x,
            menu_y,
            &state,
            on_toggle_tag,
            on_clear_tags,
        );
        let slot = Rc::clone(&self.context_popover);
        popover.connect_closed(move |p| {
            let mut guard = slot.borrow_mut();
            if guard.as_ref() == Some(p) {
                guard.take();
            }
            let pop_weak = p.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(pop) = pop_weak.upgrade() {
                    if pop.parent().is_some() {
                        pop.unparent();
                    }
                }
            });
        });
        *self.context_popover.borrow_mut() = Some(popover);
    }

    fn save_prefs(&self) {
        if !self.is_smoke_test && self.picker_mode == PickerMode::None {
            let _ = self.prefs.borrow().save();
        }
    }

    fn set_view_mode(self: &Rc<Self>, mode: ViewMode) {
        let same = {
            let mut p = self.prefs.borrow_mut();
            if p.view_mode == mode {
                true
            } else {
                p.view_mode = mode;
                false
            }
        };
        if same {
            self.chrome.set_view_mode(mode);
            self.sync_menu_states();
            return;
        }
        self.save_prefs();
        self.chrome.set_view_mode(mode);
        self.view.set_mode(mode);
        self.sync_menu_states();
    }

    fn set_sort_key(self: &Rc<Self>, key: SortKey) {
        self.prefs.borrow_mut().sort_key = key;
        self.save_prefs();
        self.apply_sort_change();
    }

    fn handle_sort_requested(self: &Rc<Self>, key: SortKey) {
        {
            let mut p = self.prefs.borrow_mut();
            if p.sort_key == key {
                p.sort_order = match p.sort_order {
                    SortOrder::Ascending => SortOrder::Descending,
                    SortOrder::Descending => SortOrder::Ascending,
                };
            } else {
                p.sort_key = key;
                p.sort_order = SortOrder::Ascending;
            }
        }
        self.save_prefs();
        self.apply_sort_change();
    }

    fn toggle_sort_order(self: &Rc<Self>) {
        {
            let mut p = self.prefs.borrow_mut();
            p.sort_order = match p.sort_order {
                SortOrder::Ascending => SortOrder::Descending,
                SortOrder::Descending => SortOrder::Ascending,
            };
        }
        self.save_prefs();
        self.apply_sort_change();
    }

    fn toggle_folders_first(self: &Rc<Self>) {
        {
            let mut p = self.prefs.borrow_mut();
            p.folders_first = !p.folders_first;
        }
        self.save_prefs();
        self.apply_sort_change();
    }

    fn toggle_hidden(self: &Rc<Self>) {
        {
            let mut p = self.prefs.borrow_mut();
            p.show_hidden = !p.show_hidden;
        }
        self.save_prefs();
        self.view
            .set_sort_options(sort_options_from_prefs(&self.prefs.borrow()));
        self.sync_menu_states();
        self.load_active_tab(true);
    }

    fn apply_sort_change(self: &Rc<Self>) {
        let prefs = self.prefs.borrow().clone();
        let sort_opts = sort_options_from_prefs(&prefs);
        self.view.set_sort_options(sort_opts.clone());
        self.view.set_sort_indicator(prefs.sort_key, prefs.sort_order);

        let cur_idx = self.active_tab_idx.get();
        let (loc, entries, sel) = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(cur_idx) else {
                return;
            };
            sort_entries(&mut tab.entries, &sort_opts);
            (
                tab.location.clone(),
                tab.entries.clone(),
                tab.selected_paths.clone(),
            )
        };
        self.view.set_entries(&loc, entries, true);
        if !sel.is_empty() {
            self.view.set_selected_paths(&sel);
        }
        self.sync_menu_states();
    }

    fn toggle_sidebar(self: &Rc<Self>) {
        let next = {
            let mut p = self.prefs.borrow_mut();
            p.show_sidebar = !p.show_sidebar;
            p.show_sidebar
        };
        self.save_prefs();
        self.sidebar.widget().set_visible(next);
        self.chrome.set_sidebar_visible(next);
        self.sync_menu_states();
    }

    fn set_preview_pane_visible(self: &Rc<Self>, visible: bool) {
        self.prefs.borrow_mut().show_preview_pane = visible;
        self.save_prefs();
        self.view.set_preview_pane_visible(visible);
        self.sync_menu_states();
    }

    fn toggle_pathbar(self: &Rc<Self>) {
        {
            let mut p = self.prefs.borrow_mut();
            p.show_path_bar = !p.show_path_bar;
        }
        self.save_prefs();
        self.update_pathbar();
        self.sync_menu_states();
    }

    fn toggle_statusbar(self: &Rc<Self>) {
        {
            let mut p = self.prefs.borrow_mut();
            p.show_status_bar = !p.show_status_bar;
        }
        self.save_prefs();
        self.update_statusbar();
        self.sync_menu_states();
    }

    fn alloc_op_id(&self) -> u64 {
        let id = self.next_op_id.get();
        self.next_op_id.set(id.wrapping_add(1).max(1));
        id
    }

    fn apply_terminal_paned_position(&self) {
        let total_h = self.content_paned.height();
        if total_h < MIN_TERMINAL_HEIGHT + MIN_FILES_HEIGHT {
            return;
        }
        let target_term_h = clamp_terminal_height(self.terminal_height.get(), total_h);
        let pos = (total_h - target_term_h).max(MIN_FILES_HEIGHT);
        self.terminal_pos_guard.set(true);
        self.content_paned.set_position(pos);
        self.terminal_pos_guard.set(false);
    }

    fn adjust_terminal_height_by_drag(&self, dy: f64) {
        if !self.terminal_visible.get() {
            return;
        }
        let total_h = self.content_paned.height();
        if total_h < MIN_TERMINAL_HEIGHT + MIN_FILES_HEIGHT {
            return;
        }
        let new_pos = (self.content_paned.position() + dy.round() as i32)
            .clamp(MIN_FILES_HEIGHT, total_h - MIN_TERMINAL_HEIGHT);
        let new_term_h = clamp_terminal_height(total_h - new_pos, total_h);
        self.terminal_height.set(new_term_h);
        self.prefs.borrow_mut().terminal_height = new_term_h;
        self.terminal_pos_guard.set(true);
        self.content_paned.set_position(new_pos);
        self.terminal_pos_guard.set(false);
    }

    fn toggle_terminal(self: &Rc<Self>) {
        let next = !self.terminal_visible.get();
        self.set_terminal_visible(next);
    }

    fn set_terminal_visible(self: &Rc<Self>, visible: bool) {
        if self.picker_mode != PickerMode::None {
            return;
        }
        self.terminal_visible.set(visible);
        if visible {
            self.content_paned.add_css_class("terminal-open");
            self.terminal_pane.widget().set_visible(true);
            let start_dir = self.active_operation_dir();
            let dir = if !is_virtual_path(&start_dir) && start_dir.is_dir() {
                start_dir
            } else {
                user_dirs().home
            };
            self.terminal_pane.ensure_started(&dir);
            if self.content_paned.height() >= MIN_TERMINAL_HEIGHT + MIN_FILES_HEIGHT {
                self.apply_terminal_paned_position();
            } else {
                let iw = Rc::downgrade(self);
                glib::idle_add_local_once(move || {
                    if let Some(i) = iw.upgrade() {
                        if i.terminal_visible.get() {
                            i.apply_terminal_paned_position();
                        }
                    }
                });
            }
            if !self.is_smoke_test {
                self.terminal_pane.focus_terminal();
            }
        } else {
            self.content_paned.remove_css_class("terminal-open");
            self.terminal_pane.widget().set_visible(false);
            if !self.is_smoke_test {
                self.view.focus_active();
            }
        }
        self.chrome.set_terminal_active(visible);
        if !self.is_smoke_test {
            let mut p = self.prefs.borrow_mut();
            p.show_terminal = visible;
            p.terminal_height = self.terminal_height.get().max(MIN_TERMINAL_HEIGHT);
            drop(p);
            self.save_prefs();
        }
        self.sync_menu_states();
    }

    fn sync_terminal_cwd_to_active_tab(&self) {
        let loc = self.active_operation_dir();
        if is_virtual_path(&loc) || !loc.is_dir() {
            return;
        }
        let same_as_last = self
            .last_terminal_cwd
            .borrow()
            .as_ref()
            .is_some_and(|p| p == &loc);
        if same_as_last {
            return;
        }
        *self.last_terminal_cwd.borrow_mut() = Some(loc.clone());
        self.terminal_pane.log_nav_op(&loc, LogSource::Gui);
        self.terminal_pane.sync_cwd_from_finder(&loc);
    }

    fn reveal_path_from_log(self: &Rc<Self>, path: PathBuf) {
        if path.is_dir() {
            self.navigate_to(path, None, true);
            return;
        }
        if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            let cur_idx = self.active_tab_idx.get();
            if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
                if tab.location == parent {
                    tab.selected_paths = vec![path.clone()];
                    drop(tab);
                    self.view.set_selected_paths(&[path]);
                    return;
                }
                tab.history_back
                    .push((tab.location.clone(), tab.sidebar_row_id.clone()));
                tab.history_forward.clear();
                tab.location = parent.to_path_buf();
                tab.sidebar_row_id = None;
                tab.pending_select_paths = vec![path];
                tab.selected_paths.clear();
                tab.search_query.clear();
                tab.search_active = false;
            }
            self.chrome.set_search_open(false, false);
            self.refresh_chrome_for_active_tab();
            self.load_active_tab(false);
        }
    }

    fn handle_terminal_cwd_changed(self: &Rc<Self>, dir: PathBuf) {
        if !dir.is_dir() || is_virtual_path(&dir) {
            return;
        }
        *self.last_terminal_cwd.borrow_mut() = Some(dir.clone());
        let cur = self.active_tab_location();
        if cur != dir {
            self.navigate_to(dir, None, true);
        }
    }

    fn adjust_icon_size(self: &Rc<Self>, delta: i32) {
        let px = {
            let mut p = self.prefs.borrow_mut();
            let next = (p.icon_size as i32 + delta).clamp(32, 128) as u32;
            p.icon_size = next;
            next
        };
        self.save_prefs();
        self.view.set_icon_size(px);
        self.chrome.set_icon_size(px);
    }

    fn set_icon_size_exact(self: &Rc<Self>, px: u32) {
        let clamped = px.clamp(32, 128);
        {
            let mut p = self.prefs.borrow_mut();
            if p.icon_size == clamped {
                return;
            }
            p.icon_size = clamped;
        }
        self.save_prefs();
        self.view.set_icon_size(clamped);
    }

    fn cmd_new_window(&self) {
        let loc = self.active_tab_location();
        let mut opts = CliOptions::default();
        opts.new_window = true;
        if !is_virtual_path(&loc) {
            opts.directory = Some(loc);
        } else {
            opts.targets.push(loc.to_string_lossy().into_owned());
        }
        let win = FinderWindow::new(&self.app, &opts, Rc::new(Cell::new(0)));
        win.present();
    }

    fn cmd_new_folder(self: &Rc<Self>) {
        let loc = self.active_operation_dir();
        if is_virtual_path(&loc) || is_in_trash(&loc) {
            return;
        }
        let iw = Rc::downgrade(self);
        dialogs::show_new_folder_dialog(
            self.window.upcast_ref(),
            loc,
            Box::new(move |created| {
                let Some(inner) = iw.upgrade() else {
                    return;
                };
                inner.terminal_pane.log_instant_op(
                    "mkdir",
                    &[created.to_string_lossy().into_owned()],
                    Some(created.clone()),
                    true,
                    None,
                );
                inner.undo_stack.borrow_mut().push(UndoAction::CreatedFolder(created.clone()));
                let cur_idx = inner.active_tab_idx.get();
                if let Some(tab) = inner.tabs.borrow_mut().get_mut(cur_idx) {
                    tab.pending_select_paths = vec![created];
                }
                inner.load_active_tab(true);
            }),
        );
    }

    fn cmd_open_selected(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() {
            return;
        }
        if selected.len() == 1 {
            self.handle_item_activated(selected[0].clone());
            return;
        }
        if self.active_tab_in_trash() {
            return;
        }
        if selected.iter().all(|p| is_auto_extract_archive(p)) {
            self.run_extract_async(selected, None, ExtractMode::Smart);
            return;
        }
        for p in selected {
            if !p.is_dir() {
                let _ = open_path_default(&p);
            }
        }
    }

    fn cmd_open_with(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() || self.active_tab_in_trash() {
            return;
        }
        dialogs::show_open_with_dialog(
            self.window.upcast_ref(),
            selected,
            Box::new(|| {}),
        );
    }

    fn current_quicklook_target(&self) -> Option<(FileEntry, usize, usize)> {
        let tabs = self.tabs.borrow();
        let idx = self.active_tab_idx.get().min(tabs.len().saturating_sub(1));
        let tab = tabs.get(idx)?;
        if tab.entries.is_empty() {
            return None;
        }
        let target = self
            .view
            .primary_entry()
            .or_else(|| {
                tab.selected_paths
                    .first()
                    .and_then(|p| tab.entries.iter().find(|e| &e.path == p).cloned())
            });
        let entry = target?;
        let pos = tab
            .entries
            .iter()
            .position(|e| e.path == entry.path)
            .unwrap_or(0);
        Some((entry, pos, tab.entries.len()))
    }

    fn ensure_quicklook(self: &Rc<Self>) -> Rc<QuickLookWindow> {
        if let Some(ref ql) = *self.quicklook.borrow() {
            return Rc::clone(ql);
        }
        let iw_open = Rc::downgrade(self);
        let on_open: Rc<dyn Fn(PathBuf)> = Rc::new(move |path| {
            if let Some(i) = iw_open.upgrade() {
                if let Some(ref ql) = *i.quicklook.borrow() {
                    ql.close();
                }
                i.handle_item_activated(path);
            }
        });
        let iw_step = Rc::downgrade(self);
        let on_step: Rc<dyn Fn(i32)> = Rc::new(move |delta| {
            let Some(i) = iw_step.upgrade() else {
                return;
            };
            if let Some(entry) = i.view.step_selection(delta) {
                let total = {
                    let tabs = i.tabs.borrow();
                    let idx = i.active_tab_idx.get().min(tabs.len().saturating_sub(1));
                    tabs.get(idx).map(|t| t.entries.len()).unwrap_or(1)
                };
                let pos = {
                    let tabs = i.tabs.borrow();
                    let idx = i.active_tab_idx.get().min(tabs.len().saturating_sub(1));
                    tabs.get(idx)
                        .and_then(|t| t.entries.iter().position(|e| e.path == entry.path))
                        .unwrap_or(0)
                };
                if let Some(ref ql) = *i.quicklook.borrow() {
                    ql.show_entry(&entry, pos, total);
                }
            }
        });
        let ql = Rc::new(QuickLookWindow::new(
            self.window.upcast_ref(),
            Rc::clone(&self.preview_cache),
            on_open,
            on_step,
        ));
        *self.quicklook.borrow_mut() = Some(Rc::clone(&ql));
        ql
    }

    fn cmd_toggle_quicklook(self: &Rc<Self>) {
        if let Some(ref ql) = *self.quicklook.borrow() {
            if ql.is_visible() {
                ql.close();
                return;
            }
        }
        let Some((entry, idx, total)) = self.current_quicklook_target() else {
            return;
        };
        let ql = self.ensure_quicklook();
        ql.show_entry(&entry, idx, total);
    }

    fn cmd_airdrop(&self) {
        let selected = self.view.selected_paths();
        if !can_send_airdrop(&selected, self.active_tab_in_trash()) {
            return;
        }
        if let Err(e) = open_airdrop(&selected) {
            dialogs::show_error_dialog(
                Some(self.window.upcast_ref()),
                &tr("File Sharing"),
                &e.to_string(),
            );
        }
    }

    fn cmd_compress(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() || self.active_tab_in_trash() {
            return;
        }
        let dir = selected[0]
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.active_tab_location());
        if is_virtual_path(&dir) {
            return;
        }
        let default_name = default_compress_stem(&selected);

        let iw = Rc::downgrade(self);
        dialogs::show_compress_dialog(
            self.window.upcast_ref(),
            dir,
            &default_name,
            Box::new(move |archive_dest| {
                let Some(inner) = iw.upgrade() else {
                    return;
                };
                inner.run_compress_async(selected, archive_dest);
            }),
        );
    }

    fn start_op_pulse(
        self: &Rc<Self>,
        done: &Rc<Cell<bool>>,
        current_prog: &Rc<RefCell<OpProgress>>,
    ) {
        let iw = Rc::downgrade(self);
        let done_tick = Rc::clone(done);
        let prog_tick = Rc::clone(current_prog);
        glib::timeout_add_local(Duration::from_millis(120), move || {
            if done_tick.get() {
                return glib::ControlFlow::Break;
            }
            let Some(inner) = iw.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let prog = prog_tick.borrow().clone();
            inner
                .chrome
                .set_op_progress(Some(&prog), inner.prefs.borrow().show_status_bar);
            glib::ControlFlow::Continue
        });
    }

    fn run_compress_async(self: &Rc<Self>, sources: Vec<PathBuf>, archive_dest: PathBuf) {
        let name = archive_dest
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let prog = OpProgress {
            kind: FileOpKind::Compress,
            current_item: format!("{} {name}", tr("Compressing…")),
            completed_bytes: 0,
            total_bytes: 0,
            completed_files: 0,
            total_files: 0,
        };
        let done = Rc::new(Cell::new(false));
        let current_prog = Rc::new(RefCell::new(prog.clone()));
        self.chrome
            .set_op_progress(Some(&prog), self.prefs.borrow().show_status_bar);
        self.start_op_pulse(&done, &current_prog);

        let op_id = self.alloc_op_id();
        let mut op_args: Vec<String> = sources
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        op_args.push(archive_dest.to_string_lossy().into_owned());
        self.terminal_pane
            .begin_streaming_op(op_id, "compress", &op_args, Some(archive_dest.clone()));

        let iw = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let dest_bg = archive_dest.clone();
            let res = gio::spawn_blocking(move || compress_paths(&sources, &dest_bg)).await;
            done.set(true);
            let Some(inner) = iw.upgrade() else {
                return;
            };
            inner
                .chrome
                .set_op_progress(None, inner.prefs.borrow().show_status_bar);
            match res {
                Ok(Ok(created)) => {
                    inner.terminal_pane.finish_streaming_op(
                        op_id,
                        &created.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| tr("Completed").into_owned()),
                        &[],
                        false,
                    );
                    let cur_idx = inner.active_tab_idx.get();
                    if let Some(tab) = inner.tabs.borrow_mut().get_mut(cur_idx) {
                        tab.pending_select_paths = vec![created];
                    }
                    inner.load_active_tab(true);
                }
                Ok(Err(e)) => {
                    let msg = e.to_string();
                    inner.terminal_pane.finish_streaming_op(
                        op_id,
                        &tr("Failed to compress:"),
                        &[msg.clone()],
                        false,
                    );
                    dialogs::show_error_dialog(
                        Some(inner.window.upcast_ref()),
                        &tr("Failed to compress:"),
                        &msg,
                    );
                }
                Err(_) => {
                    inner.terminal_pane.finish_streaming_op(
                        op_id,
                        &tr("Failed to compress:"),
                        &["background task failed".to_string()],
                        false,
                    );
                }
            }
        });
    }

    fn selected_archives(&self) -> Option<Vec<PathBuf>> {
        let selected = self.view.selected_paths();
        if selected.is_empty()
            || self.active_tab_in_trash()
            || !selected.iter().all(|p| is_supported_archive(p))
        {
            return None;
        }
        Some(selected)
    }

    fn cmd_extract_here(self: &Rc<Self>) {
        let Some(archives) = self.selected_archives() else {
            return;
        };
        self.run_extract_async(archives, None, ExtractMode::Smart);
    }

    fn cmd_extract_to_subfolder(self: &Rc<Self>) {
        let Some(archives) = self.selected_archives() else {
            return;
        };
        self.run_extract_async(archives, None, ExtractMode::Subfolder);
    }

    fn cmd_extract_to(self: &Rc<Self>) {
        let Some(archives) = self.selected_archives() else {
            return;
        };
        let initial_dir = archives[0]
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.active_tab_location());
        let fd = gtk::FileDialog::builder()
            .title(&*tr("Extract to…"))
            .initial_folder(&gio::File::for_path(&initial_dir))
            .modal(true)
            .build();
        let iw = Rc::downgrade(self);
        fd.select_folder(
            Some(self.window.upcast_ref::<gtk::Window>()),
            gio::Cancellable::NONE,
            move |res| {
                let Ok(file) = res else {
                    return;
                };
                let Some(dest) = file.path() else {
                    return;
                };
                if let Some(inner) = iw.upgrade() {
                    inner.run_extract_async(archives, Some(dest), ExtractMode::Smart);
                }
            },
        );
    }

    fn run_extract_async(
        self: &Rc<Self>,
        archives: Vec<PathBuf>,
        dest_dir: Option<PathBuf>,
        mode: ExtractMode,
    ) {
        if archives.is_empty() {
            return;
        }
        let total = archives.len();
        let first_name = archives[0]
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let initial_prog = OpProgress {
            kind: FileOpKind::Extract,
            current_item: format!("{} {first_name}", tr("Extracting…")),
            completed_bytes: 0,
            total_bytes: 0,
            completed_files: 0,
            total_files: if total > 1 { total } else { 0 },
        };
        let done = Rc::new(Cell::new(false));
        let current_prog = Rc::new(RefCell::new(initial_prog.clone()));
        self.chrome
            .set_op_progress(Some(&initial_prog), self.prefs.borrow().show_status_bar);
        self.start_op_pulse(&done, &current_prog);

        let op_id = self.alloc_op_id();
        let mut op_args: Vec<String> = archives
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        if let Some(ref dest) = dest_dir {
            op_args.push("-C".to_string());
            op_args.push(dest.to_string_lossy().into_owned());
        }
        self.terminal_pane.begin_streaming_op(
            op_id,
            "extract",
            &op_args,
            dest_dir.clone().or_else(|| archives.first().and_then(|p| p.parent().map(Path::to_path_buf))),
        );

        let iw = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut extracted = Vec::new();
            let mut errors = Vec::new();

            for (idx, archive) in archives.into_iter().enumerate() {
                let name = archive
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let step_prog = OpProgress {
                    kind: FileOpKind::Extract,
                    current_item: format!("{} {name}", tr("Extracting…")),
                    completed_bytes: 0,
                    total_bytes: 0,
                    completed_files: idx,
                    total_files: if total > 1 { total } else { 0 },
                };
                *current_prog.borrow_mut() = step_prog.clone();
                if let Some(inner) = iw.upgrade() {
                    inner
                        .chrome
                        .set_op_progress(Some(&step_prog), inner.prefs.borrow().show_status_bar);
                    inner
                        .terminal_pane
                        .update_streaming_op(op_id, &step_prog);
                }
                let dest_arg = dest_dir.clone();
                let res = gio::spawn_blocking(move || {
                    extract_archive_with_mode(&archive, dest_arg.as_deref(), mode)
                })
                .await;
                match res {
                    Ok(Ok(path)) => extracted.push(path),
                    Ok(Err(e)) => errors.push(format!("{name}: {e}")),
                    Err(_) => errors.push(format!("{name}: background task failed")),
                }
            }

            done.set(true);
            let Some(inner) = iw.upgrade() else {
                return;
            };
            inner
                .chrome
                .set_op_progress(None, inner.prefs.borrow().show_status_bar);
            let summary = format!("{} ({})", tr("Completed"), extracted.len());
            inner
                .terminal_pane
                .finish_streaming_op(op_id, &summary, &errors, false);

            if !extracted.is_empty() {
                let cur_loc = inner.active_tab_location();
                match dest_dir {
                    Some(ref dir) if *dir != cur_loc => {
                        inner.open_new_tab_at(dir.clone(), None, extracted.into_iter().next());
                    }
                    _ => {
                        let cur_idx = inner.active_tab_idx.get();
                        if let Some(tab) = inner.tabs.borrow_mut().get_mut(cur_idx) {
                            tab.pending_select_paths = extracted;
                        }
                        inner.load_active_tab(true);
                    }
                }
            }

            if !errors.is_empty() {
                dialogs::show_error_dialog(
                    Some(inner.window.upcast_ref()),
                    &tr("Failed to extract:"),
                    &errors.join("\n"),
                );
            }
        });
    }

    fn cmd_copy(&self, mode: ClipboardMode) {
        let selected = self.view.selected_paths();
        if selected.is_empty() || self.active_tab_in_trash() {
            return;
        }
        let op_cmd = if mode == ClipboardMode::Copy {
            "copy"
        } else {
            "cut"
        };
        let op_args: Vec<String> = selected
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let target_path = selected.first().cloned();
        let payload = ClipboardPayload {
            mode,
            paths: selected,
        };
        *self.internal_clipboard.borrow_mut() = Some(payload.clone());

        let gnome_bytes =
            glib::Bytes::from_owned(finder_model::format_gnome_copied_files(&payload).into_bytes());
        let uri_bytes =
            glib::Bytes::from_owned(finder_model::format_uri_list(&payload.paths).into_bytes());
        let plain_text = payload
            .paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let text_bytes = glib::Bytes::from_owned(plain_text.into_bytes());

        let p1 = gdk::ContentProvider::for_bytes("x-special/gnome-copied-files", &gnome_bytes);
        let p2 = gdk::ContentProvider::for_bytes("text/uri-list", &uri_bytes);
        let p3 = gdk::ContentProvider::for_bytes("text/plain;charset=utf-8", &text_bytes);
        let union = gdk::ContentProvider::new_union(&[p1, p2, p3]);
        let _ = self.clipboard().set_content(Some(&union));
        self.terminal_pane.log_instant_op(
            op_cmd,
            &op_args,
            target_path,
            true,
            Some(&tr("Clipboard")),
        );
        self.sync_menu_states();
    }

    fn clipboard(&self) -> gdk::Clipboard {
        gtk::prelude::WidgetExt::display(&self.window).clipboard()
    }

    fn cmd_copy_path(&self) {
        let selected = self.view.selected_paths();
        if selected.is_empty() {
            return;
        }
        let text = selected
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        self.clipboard().set_text(&text);
    }

    fn cmd_paste(self: &Rc<Self>) {
        let mut dest_dir = self.active_operation_dir();
        let selected = self.view.selected_paths();
        if selected.len() == 1 && selected[0].is_dir() && !is_in_trash(&selected[0]) {
            dest_dir = selected[0].clone();
        }
        if is_virtual_path(&dest_dir) || is_in_trash(&dest_dir) {
            return;
        }

        let clipboard = self.clipboard();
        let formats = clipboard.formats();
        let has_gnome = formats.contain_mime_type("x-special/gnome-copied-files");
        let has_uris = formats.contain_mime_type("text/uri-list");
        let iw = Rc::downgrade(self);

        glib::spawn_future_local(async move {
            let mut payload: Option<ClipboardPayload> = None;
            if has_gnome {
                if let Some(txt) = read_clipboard_bytes(&clipboard, "x-special/gnome-copied-files").await {
                    payload = parse_gnome_copied_files(&txt);
                }
            }
            if payload.is_none() && has_uris {
                if let Some(txt) = read_clipboard_bytes(&clipboard, "text/uri-list").await {
                    let paths = parse_uri_list(&txt);
                    if !paths.is_empty() {
                        payload = Some(ClipboardPayload {
                            mode: ClipboardMode::Copy,
                            paths,
                        });
                    }
                }
            }

            let Some(inner) = iw.upgrade() else {
                return;
            };
            if payload.is_none() {
                payload = inner.internal_clipboard.borrow().clone();
            }
            let Some(p) = payload else {
                return;
            };
            if p.paths.is_empty() {
                return;
            }
            let is_copy = p.mode == ClipboardMode::Copy;
            if !is_copy {
                *inner.internal_clipboard.borrow_mut() = None;
                if inner.clipboard().is_local() {
                    let _ = inner.clipboard().set_content(gdk::ContentProvider::NONE);
                }
            }
            inner.start_transfer_op(p.paths, dest_dir, is_copy);
        });
    }

    fn cmd_duplicate(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() || self.active_tab_in_trash() {
            return;
        }
        let dup_args: Vec<String> = selected
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let iw = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let res = gio::spawn_blocking(move || duplicate_paths(&selected)).await;
            let Some(inner) = iw.upgrade() else {
                return;
            };
            match res {
                Ok(Ok((created, undo))) => {
                    let msg = format!("{} items", created.len());
                    inner.terminal_pane.log_instant_op(
                        "cp -a",
                        &dup_args,
                        created.first().cloned(),
                        true,
                        Some(&msg),
                    );
                    inner.undo_stack.borrow_mut().push(undo);
                    let cur_idx = inner.active_tab_idx.get();
                    if let Some(tab) = inner.tabs.borrow_mut().get_mut(cur_idx) {
                        tab.pending_select_paths = created;
                    }
                    inner.load_active_tab(true);
                }
                Ok(Err(e)) => {
                    let err_msg = e.to_string();
                    inner
                        .terminal_pane
                        .log_instant_op("cp -a", &dup_args, None, false, Some(&err_msg));
                    dialogs::show_error_dialog(
                        Some(inner.window.upcast_ref()),
                        &tr("Cannot copy files"),
                        &err_msg,
                    );
                }
                Err(_) => {}
            }
        });
    }

    fn cmd_rename(self: &Rc<Self>) {
        if self.active_tab_in_trash() {
            return;
        }
        let Some(entry) = self.view.primary_entry() else {
            return;
        };
        if self.view.mode() == ViewMode::Icons || self.view.mode() == ViewMode::List {
            self.view.begin_rename(&entry.path);
        } else {
            let old_path = entry.path.clone();
            let iw = Rc::downgrade(self);
            dialogs::show_rename_dialog(
                self.window.upcast_ref(),
                &entry,
                Box::new(move |new_name| {
                    if let Some(inner) = iw.upgrade() {
                        inner.perform_rename(old_path, new_name);
                    }
                }),
            );
        }
    }

    fn perform_rename(self: &Rc<Self>, old_path: PathBuf, new_name: String) {
        let old_arg = old_path.to_string_lossy().into_owned();
        match rename_path(&old_path, &new_name) {
            Ok((new_path, undo)) => {
                self.terminal_pane.log_instant_op(
                    "mv",
                    &[old_arg, new_path.to_string_lossy().into_owned()],
                    Some(new_path.clone()),
                    true,
                    None,
                );
                {
                    let mut mgr = self.tags.borrow_mut();
                    let existing_tags = mgr.tags_for(&old_path);
                    if !existing_tags.is_empty() {
                        mgr.clear_tags(&old_path);
                        for t in existing_tags {
                            mgr.add_tag(&new_path, &t);
                        }
                    }
                }
                self.undo_stack.borrow_mut().push(undo);
                let cur_idx = self.active_tab_idx.get();
                if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
                    tab.pending_select_paths = vec![new_path];
                }
                self.load_active_tab(true);
            }
            Err(e) => {
                let err_msg = e.to_string();
                self.terminal_pane.log_instant_op(
                    "mv",
                    &[old_arg, new_name],
                    Some(old_path),
                    false,
                    Some(&err_msg),
                );
                dialogs::show_error_dialog(
                    Some(self.window.upcast_ref()),
                    &tr("Failed to rename:"),
                    &err_msg,
                );
            }
        }
    }

    fn cmd_move_to_trash(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() {
            return;
        }
        if self.active_tab_in_trash() {
            self.cmd_delete_immediately();
            return;
        }
        self.trash_paths_async(selected);
    }

    fn trash_paths_async(self: &Rc<Self>, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let op_args: Vec<String> = paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let iw = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let res = gio::spawn_blocking(move || move_to_trash(&paths)).await;
            let Some(inner) = iw.upgrade() else {
                return;
            };
            match res {
                Ok(Ok((items, undo))) => {
                    let msg = format!("{} items", items.len());
                    inner.terminal_pane.log_instant_op(
                        "trash",
                        &op_args,
                        Some(user_trash_files_dir()),
                        true,
                        Some(&msg),
                    );
                    inner.undo_stack.borrow_mut().push(undo);
                    inner.sidebar.refresh_sync_places();
                    inner.load_active_tab(true);
                }
                Ok(Err(e)) => {
                    let err_msg = e.to_string();
                    inner
                        .terminal_pane
                        .log_instant_op("trash", &op_args, None, false, Some(&err_msg));
                    dialogs::show_error_dialog(
                        Some(inner.window.upcast_ref()),
                        &tr("Failed to move to Trash:"),
                        &err_msg,
                    );
                }
                Err(_) => {}
            }
        });
    }

    fn cmd_delete_immediately(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() {
            return;
        }
        let run_delete = {
            let iw = Rc::downgrade(self);
            move |paths: Vec<PathBuf>| {
                let op_args: Vec<String> = paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                glib::spawn_future_local(async move {
                    let res = gio::spawn_blocking(move || delete_permanently(&paths)).await;
                    let Some(inner) = iw.upgrade() else {
                        return;
                    };
                    match res {
                        Ok(Ok(_)) => {
                            inner
                                .terminal_pane
                                .log_instant_op("rm -rf", &op_args, None, true, None);
                            inner.sidebar.refresh_sync_places();
                            inner.load_active_tab(true);
                        }
                        Ok(Err(e)) => {
                            let err_msg = e.to_string();
                            inner.terminal_pane.log_instant_op(
                                "rm -rf",
                                &op_args,
                                None,
                                false,
                                Some(&err_msg),
                            );
                            dialogs::show_error_dialog(
                                Some(inner.window.upcast_ref()),
                                &tr("Failed to delete:"),
                                &err_msg,
                            );
                        }
                        Err(_) => {}
                    }
                });
            }
        };

        if self.prefs.borrow().confirm_delete_permanently {
            let count = selected.len();
            let title = format!("{} ({count})?", tr("Delete Immediately"));
            dialogs::show_confirm_dialog(
                Some(self.window.upcast_ref()),
                &title,
                &tr("This action cannot be undone."),
                &tr("Delete Immediately"),
                true,
                Box::new(move || run_delete(selected)),
            );
        } else {
            run_delete(selected);
        }
    }

    fn cmd_restore(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() || !self.active_tab_in_trash() {
            return;
        }
        let op_args: Vec<String> = selected
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let iw = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let res = gio::spawn_blocking(move || restore_from_trash(&selected)).await;
            let Some(inner) = iw.upgrade() else {
                return;
            };
            match res {
                Ok(Ok(_)) => {
                    inner
                        .terminal_pane
                        .log_instant_op("restore", &op_args, None, true, None);
                    inner.sidebar.refresh_sync_places();
                    inner.load_active_tab(true);
                }
                Ok(Err(e)) => {
                    let err_msg = e.to_string();
                    inner
                        .terminal_pane
                        .log_instant_op("restore", &op_args, None, false, Some(&err_msg));
                    dialogs::show_error_dialog(
                        Some(inner.window.upcast_ref()),
                        &tr("Failed to restore:"),
                        &err_msg,
                    );
                }
                Err(_) => {}
            }
        });
    }

    fn cmd_empty_trash(self: &Rc<Self>) {
        let run_empty = {
            let iw = Rc::downgrade(self);
            move || {
                glib::spawn_future_local(async move {
                    let res = gio::spawn_blocking(empty_trash).await;
                    let Some(inner) = iw.upgrade() else {
                        return;
                    };
                    match res {
                        Ok(Ok(_)) => {
                            inner
                                .terminal_pane
                                .log_instant_op("trash-empty", &[], Some(user_trash_files_dir()), true, None);
                            inner.sidebar.refresh_sync_places();
                            if inner.active_tab_in_trash() {
                                inner.load_active_tab(false);
                            }
                        }
                        Ok(Err(e)) => {
                            let err_msg = e.to_string();
                            inner.terminal_pane.log_instant_op(
                                "trash-empty",
                                &[],
                                Some(user_trash_files_dir()),
                                false,
                                Some(&err_msg),
                            );
                            dialogs::show_error_dialog(
                                Some(inner.window.upcast_ref()),
                                &tr("Failed to delete:"),
                                &err_msg,
                            );
                        }
                        Err(_) => {}
                    }
                });
            }
        };

        if self.prefs.borrow().confirm_empty_trash {
            dialogs::show_confirm_dialog(
                Some(self.window.upcast_ref()),
                &tr("Empty Trash"),
                &tr("Are you sure you want to permanently delete items in the Trash?"),
                &tr("Empty Trash"),
                true,
                Box::new(run_empty),
            );
        } else {
            run_empty();
        }
    }

    fn cmd_get_info(self: &Rc<Self>) {
        let mut paths = self.view.selected_paths();
        if paths.is_empty() {
            let loc = self.active_operation_dir();
            if is_virtual_path(&loc) {
                return;
            }
            paths.push(loc);
        }
        self.open_get_info_for(paths);
    }

    fn open_get_info_for(self: &Rc<Self>, paths: Vec<PathBuf>) {
        let iw = Rc::downgrade(self);
        dialogs::show_get_info_dialog(
            Some(self.window.upcast_ref()),
            paths,
            Rc::clone(&self.tags),
            Box::new(move || {
                if let Some(inner) = iw.upgrade() {
                    inner.view.refresh_tags();
                    inner.load_active_tab(true);
                }
            }),
        );
    }

    fn cmd_add_to_favorites(&self) {
        let selected = self.view.selected_paths();
        let target = if selected.len() == 1 && selected[0].is_dir() {
            selected[0].clone()
        } else if selected.is_empty() {
            let loc = self.active_operation_dir();
            if is_virtual_path(&loc) || !loc.is_dir() {
                return;
            }
            loc
        } else {
            return;
        };

        if is_in_trash(&target) {
            return;
        }
        if add_gtk_bookmark(&target, None).is_ok() {
            self.sidebar.refresh_sync_places();
            self.sync_sidebar_selection();
        }
    }

    fn cmd_open_in_terminal(&self) {
        let selected = self.view.selected_paths();
        let target = if selected.len() == 1 && selected[0].is_dir() {
            selected[0].clone()
        } else if selected.len() == 1 {
            selected[0]
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.active_operation_dir())
        } else {
            self.active_operation_dir()
        };
        if is_virtual_path(&target) {
            return;
        }
        if let Err(e) = open_in_terminal(&target) {
            dialogs::show_error_dialog(
                Some(self.window.upcast_ref()),
                &tr("Cannot open terminal."),
                &e.to_string(),
            );
        }
    }

    fn cmd_show_in_enclosing(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.len() != 1 {
            return;
        }
        let target = selected[0].clone();
        let Some(parent) = target.parent().map(Path::to_path_buf) else {
            return;
        };
        let cur_idx = self.active_tab_idx.get();
        if let Some(tab) = self.tabs.borrow_mut().get_mut(cur_idx) {
            tab.history_back
                .push((tab.location.clone(), tab.sidebar_row_id.clone()));
            tab.history_forward.clear();
            tab.location = parent;
            tab.sidebar_row_id = None;
            tab.pending_select_paths = vec![target];
            tab.selected_paths.clear();
            tab.search_query.clear();
            tab.search_active = false;
        }
        self.chrome.set_search_open(false, false);
        self.refresh_chrome_for_active_tab();
        self.load_active_tab(false);
    }

    fn cmd_undo(self: &Rc<Self>) {
        let res = self.undo_stack.borrow_mut().undo();
        match res {
            Ok(Some(desc)) => {
                self.terminal_pane
                    .log_instant_op("undo", &[], None, true, Some(&desc));
                self.sidebar.refresh_sync_places();
                self.load_active_tab(true);
            }
            Ok(None) => {}
            Err(e) => {
                let err_msg = e.to_string();
                self.terminal_pane
                    .log_instant_op("undo", &[], None, false, Some(&err_msg));
                dialogs::show_error_dialog(
                    Some(self.window.upcast_ref()),
                    &tr("Failed to undo:"),
                    &err_msg,
                );
            }
        }
        self.sync_menu_states();
    }

    fn cmd_redo(self: &Rc<Self>) {
        let res = self.undo_stack.borrow_mut().redo();
        match res {
            Ok(Some(desc)) => {
                self.terminal_pane
                    .log_instant_op("redo", &[], None, true, Some(&desc));
                self.sidebar.refresh_sync_places();
                self.load_active_tab(true);
            }
            Ok(None) => {}
            Err(e) => {
                let err_msg = e.to_string();
                self.terminal_pane
                    .log_instant_op("redo", &[], None, false, Some(&err_msg));
                dialogs::show_error_dialog(
                    Some(self.window.upcast_ref()),
                    &tr("Failed to undo:"),
                    &err_msg,
                );
            }
        }
        self.sync_menu_states();
    }

    fn cmd_go_to_folder(self: &Rc<Self>) {
        let loc = self.active_tab_location();
        let start = if is_virtual_path(&loc) {
            user_dirs().home
        } else {
            loc
        };
        let iw = Rc::downgrade(self);
        dialogs::show_go_to_folder_dialog(
            self.window.upcast_ref(),
            &start,
            Box::new(move |dest| {
                if let Some(inner) = iw.upgrade() {
                    inner.navigate_to(dest, None, true);
                }
            }),
        );
    }

    fn mount_and_open_remote_uri(self: &Rc<Self>, url: String) {
        let gfile = gio::File::for_uri(&url);
        if let Some(path) = gfile.path() {
            self.navigate_to(path, None, true);
            return;
        }
        let op = gtk::MountOperation::new(Some(&self.window));
        let iw = Rc::downgrade(self);
        let gfile_cb = gfile.clone();
        gfile.mount_enclosing_volume(
            gio::MountMountFlags::NONE,
            Some(&op),
            gio::Cancellable::NONE,
            move |res| {
                let Some(inner) = iw.upgrade() else {
                    return;
                };
                match res {
                    Ok(()) => {
                        if let Some(local) = gfile_cb.path() {
                            inner.navigate_to(local, None, true);
                        } else {
                            dialogs::show_error_dialog(
                                Some(inner.window.upcast_ref()),
                                &tr("Connect to Server"),
                                &format!("Mounted {url}, but GVfs did not provide a local path."),
                            );
                        }
                    }
                    Err(err) if err.matches(gio::IOErrorEnum::AlreadyMounted) => {
                        if let Some(local) = gfile_cb.path() {
                            inner.navigate_to(local, None, true);
                        } else {
                            dialogs::show_error_dialog(
                                Some(inner.window.upcast_ref()),
                                &tr("Connect to Server"),
                                &format!("Already mounted {url}, but GVfs did not provide a local path."),
                            );
                        }
                    }
                    Err(err) if err.matches(gio::IOErrorEnum::Cancelled) => {}
                    Err(err) => {
                        dialogs::show_error_dialog(
                            Some(inner.window.upcast_ref()),
                            &tr("Connect to Server"),
                            &format!("{url}: {err}"),
                        );
                    }
                }
            },
        );
    }

    fn cmd_connect_server(self: &Rc<Self>) {
        let iw = Rc::downgrade(self);
        dialogs::show_connect_server_dialog(
            self.window.upcast_ref(),
            Box::new(move |url| {
                if let Some(inner) = iw.upgrade() {
                    inner.mount_and_open_remote_uri(url);
                }
            }),
        );
    }

    fn cmd_view_options(self: &Rc<Self>) {
        let iw = Rc::downgrade(self);
        dialogs::show_view_options_dialog(
            self.window.upcast_ref(),
            Rc::clone(&self.prefs),
            Rc::new(move || {
                if let Some(inner) = iw.upgrade() {
                    inner.apply_prefs_to_ui();
                    inner.apply_sort_change();
                    inner.load_active_tab(true);
                }
            }),
        );
    }

    fn cmd_preferences(self: &Rc<Self>) {
        let iw = Rc::downgrade(self);
        dialogs::show_preferences_dialog(
            self.window.upcast_ref(),
            Rc::clone(&self.prefs),
            Rc::new(move || {
                if let Some(inner) = iw.upgrade() {
                    inner.apply_prefs_to_ui();
                }
            }),
        );
    }

    fn cmd_toggle_tag(self: &Rc<Self>, tag_name: &str) {
        let selected = self.view.selected_paths();
        if selected.is_empty() || self.active_tab_in_trash() {
            return;
        }
        let action_desc = {
            let mut mgr = self.tags.borrow_mut();
            let all_have = selected.iter().all(|p| mgr.has_tag(p, tag_name));
            for p in &selected {
                if all_have {
                    mgr.remove_tag(p, tag_name);
                } else {
                    mgr.add_tag(p, tag_name);
                }
            }
            mgr.save();
            if all_have {
                format!("-{tag_name}")
            } else {
                format!("+{tag_name}")
            }
        };
        let mut tag_args = vec![action_desc];
        tag_args.extend(selected.iter().map(|p| p.to_string_lossy().into_owned()));
        self.terminal_pane.log_instant_op(
            "tag",
            &tag_args,
            selected.first().cloned(),
            true,
            None,
        );
        self.view.refresh_tags();
        self.load_active_tab(true);
    }

    fn cmd_clear_tags(self: &Rc<Self>) {
        let selected = self.view.selected_paths();
        if selected.is_empty() || self.active_tab_in_trash() {
            return;
        }
        {
            let mut mgr = self.tags.borrow_mut();
            for p in &selected {
                mgr.clear_tags(p);
            }
            mgr.save();
        }
        let mut tag_args = vec!["--clear".to_string()];
        tag_args.extend(selected.iter().map(|p| p.to_string_lossy().into_owned()));
        self.terminal_pane.log_instant_op(
            "tag",
            &tag_args,
            selected.first().cloned(),
            true,
            None,
        );
        self.view.refresh_tags();
        self.load_active_tab(true);
    }

    fn cmd_run_script(&self, script: &Path) {
        let selected = self.view.selected_paths();
        let cwd = self.active_tab_location();
        let cwd = if is_virtual_path(&cwd) {
            selected
                .first()
                .and_then(|p| p.parent())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| user_dirs().home)
        } else {
            cwd
        };
        if let Err(e) = run_nautilus_script(script, &cwd, &selected) {
            dialogs::show_error_dialog(
                Some(self.window.upcast_ref()),
                &tr("Cannot run"),
                &e.to_string(),
            );
        }
    }

    fn mount_device_async(self: &Rc<Self>, dev: VolumeDevice) {
        let iw = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let dev_bg = dev.clone();
            let res = gio::spawn_blocking(move || mount_volume(&dev_bg)).await;
            let Some(inner) = iw.upgrade() else {
                return;
            };
            match res {
                Ok(Ok(Some(mp))) => {
                    inner.sidebar.refresh();
                    inner.navigate_to(mp, Some(format!("device:{}", dev.id)), true);
                }
                Ok(Ok(None)) => {
                    inner.sidebar.refresh();
                }
                Ok(Err(e)) => dialogs::show_error_dialog(
                    Some(inner.window.upcast_ref()),
                    &tr("Mount failed"),
                    &e.to_string(),
                ),
                Err(_) => {}
            }
        });
    }

    fn eject_device_async(self: &Rc<Self>, dev: VolumeDevice) {
        let iw = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let dev_bg = dev.clone();
            let res = gio::spawn_blocking(move || unmount_or_eject_volume(&dev_bg)).await;
            let Some(inner) = iw.upgrade() else {
                return;
            };
            match res {
                Ok(Ok(action)) => {
                    if let Some(ref mp) = dev.mount_point {
                        let home = user_dirs().home;
                        let mut active_affected = false;
                        {
                            let mut tabs = inner.tabs.borrow_mut();
                            let active_idx = inner.active_tab_idx.get();
                            for (i, tab) in tabs.iter_mut().enumerate() {
                                if tab.location.starts_with(mp) {
                                    tab.location = home.clone();
                                    tab.sidebar_row_id = None;
                                    if i == active_idx {
                                        active_affected = true;
                                    }
                                }
                            }
                        }
                        if active_affected {
                            inner.refresh_chrome_for_active_tab();
                            inner.load_active_tab(false);
                        }
                    }
                    let _ = action == VolumeAction::Ejected;
                    inner.sidebar.refresh();
                }
                Ok(Err(e)) => dialogs::show_error_dialog(
                    Some(inner.window.upcast_ref()),
                    &tr("Eject failed"),
                    &e.to_string(),
                ),
                Err(_) => {}
            }
        });
    }

    fn on_volumes_refreshed(self: &Rc<Self>, vols: Vec<VolumeDevice>) {
        let loc = self.active_tab_location();
        if is_virtual_path(&loc) {
            return;
        }
        if !loc.exists() {
            let home = user_dirs().home;
            if home != loc && home.is_dir() {
                self.navigate_to(home, None, false);
            }
        }
        let _ = vols;
        self.sync_sidebar_selection();
        self.update_contextual_toolbar_buttons();
    }

    fn cancel_active_op(&self) {
        if let Some(ref flag) = *self.op_cancel.borrow() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn start_transfer_op(
        self: &Rc<Self>,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        is_copy: bool,
    ) {
        if sources.is_empty() || is_virtual_path(&dest_dir) || is_in_trash(&dest_dir) {
            return;
        }
        if self.op_running.get() {
            return;
        }
        self.op_running.set(true);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.op_cancel.borrow_mut() = Some(Arc::clone(&cancel));

        let kind = if is_copy {
            FileOpKind::Copy
        } else {
            FileOpKind::Move
        };
        let op_id = self.alloc_op_id();
        let op_cmd = if is_copy { "cp -r" } else { "mv" };
        let mut op_args: Vec<String> = sources
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        op_args.push(dest_dir.to_string_lossy().into_owned());
        self.terminal_pane
            .begin_streaming_op(op_id, op_cmd, &op_args, Some(dest_dir.clone()));

        let initial_prog = OpProgress {
            kind,
            current_item: tr("Preparing…").into_owned(),
            completed_bytes: 0,
            total_bytes: 0,
            completed_files: 0,
            total_files: sources.len(),
        };
        self.chrome
            .set_op_progress(Some(&initial_prog), self.prefs.borrow().show_status_bar);

        let (tx, rx) = mpsc::channel::<OpThreadMsg>();
        let cancel_bg = Arc::clone(&cancel);
        let dest_bg = dest_dir.clone();

        std::thread::spawn(move || {
            let mut apply_all: Option<ConflictResolution> = None;
            let mut created_or_moved = Vec::new();
            let mut moved_pairs = Vec::new();
            let mut errors = Vec::new();
            let last_emit = Cell::new(Instant::now());

            for src in &sources {
                if cancel_bg.load(Ordering::Relaxed) {
                    break;
                }
                let Some(fname) = src.file_name() else {
                    continue;
                };
                let same_parent = same_parent_dir(src, &dest_bg);
                if !is_copy && same_parent {
                    continue;
                }

                let default_target = dest_bg.join(fname);
                let resolution = if is_copy && same_parent {
                    ConflictResolution::KeepBoth
                } else if std::fs::symlink_metadata(&default_target).is_ok() {
                    if let Some(cached) = apply_all {
                        cached
                    } else {
                        let (rtx, rrx) = mpsc::sync_channel(1);
                        if tx
                            .send(OpThreadMsg::NeedConflict {
                                src: src.clone(),
                                dst: default_target,
                                reply: rtx,
                            })
                            .is_err()
                        {
                            break;
                        }
                        let Ok((chosen, remember)) = rrx.recv() else {
                            break;
                        };
                        if remember {
                            apply_all = Some(chosen);
                        }
                        chosen
                    }
                } else {
                    ConflictResolution::Ask
                };

                if resolution == ConflictResolution::Skip {
                    continue;
                }

                let progress_cb = |p: &OpProgress| {
                    if last_emit.get().elapsed() >= Duration::from_millis(30) {
                        let _ = tx.send(OpThreadMsg::Progress(p.clone()));
                        last_emit.set(Instant::now());
                    }
                };

                if is_copy {
                    match finder_ops::copy_paths(
                        std::slice::from_ref(src),
                        &dest_bg,
                        resolution,
                        Some(&progress_cb),
                    ) {
                        Ok((paths, _)) => created_or_moved.extend(paths),
                        Err(e) => errors.push(e.to_string()),
                    }
                } else {
                    match finder_ops::move_paths(
                        std::slice::from_ref(src),
                        &dest_bg,
                        resolution,
                        Some(&progress_cb),
                    ) {
                        Ok((paths, UndoAction::Moved(pairs))) => {
                            created_or_moved.extend(paths);
                            moved_pairs.extend(pairs);
                        }
                        Ok((paths, _)) => created_or_moved.extend(paths),
                        Err(e) => errors.push(e.to_string()),
                    }
                }
            }

            let undo = if created_or_moved.is_empty() {
                None
            } else if is_copy {
                Some(UndoAction::Copied(created_or_moved.clone()))
            } else if !moved_pairs.is_empty() {
                Some(UndoAction::Moved(moved_pairs))
            } else {
                None
            };

            let _ = tx.send(OpThreadMsg::Finished {
                kind,
                created_or_moved,
                undo,
                errors,
                cancelled: cancel_bg.load(Ordering::Relaxed),
            });
        });

        let iw = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(33), move || {
            let Some(inner) = iw.upgrade() else {
                return glib::ControlFlow::Break;
            };

            while let Ok(msg) = rx.try_recv() {
                match msg {
                    OpThreadMsg::Progress(p) => {
                        inner
                            .chrome
                            .set_op_progress(Some(&p), inner.prefs.borrow().show_status_bar);
                        inner.terminal_pane.update_streaming_op(op_id, &p);
                    }
                    OpThreadMsg::NeedConflict { src, dst, reply } => {
                        dialogs::show_conflict_dialog(
                            inner.window.upcast_ref(),
                            &src,
                            &dst,
                            Box::new(move |res, apply_all| {
                                let _ = reply.send((res, apply_all));
                            }),
                        );
                    }
                    OpThreadMsg::Finished {
                        kind: _kind,
                        created_or_moved,
                        undo,
                        errors,
                        cancelled,
                    } => {
                        inner.op_running.set(false);
                        *inner.op_cancel.borrow_mut() = None;
                        inner
                            .chrome
                            .set_op_progress(None, inner.prefs.borrow().show_status_bar);
                        let summary = format!("{} ({})", tr("Completed"), created_or_moved.len());
                        inner
                            .terminal_pane
                            .finish_streaming_op(op_id, &summary, &errors, cancelled);

                        if let Some(act) = undo {
                            inner.undo_stack.borrow_mut().push(act);
                        }
                        if !created_or_moved.is_empty() && !cancelled {
                            if inner.active_tab_location() == dest_dir {
                                let cur_idx = inner.active_tab_idx.get();
                                if let Some(tab) = inner.tabs.borrow_mut().get_mut(cur_idx) {
                                    tab.pending_select_paths = created_or_moved;
                                }
                            }
                            inner.load_active_tab(true);
                        } else if !created_or_moved.is_empty() {
                            inner.load_active_tab(true);
                        }
                        if !errors.is_empty() {
                            dialogs::show_error_dialog(
                                Some(inner.window.upcast_ref()),
                                &tr("Error"),
                                &errors.join("\n"),
                            );
                        }
                        inner.sync_menu_states();
                        return glib::ControlFlow::Break;
                    }
                }
            }

            glib::ControlFlow::Continue
        });
    }

    fn finish_picker_cancel(&self) {
        if !self.picker_finished.get() {
            self.picker_exit_code.set(1);
            self.picker_finished.set(true);
        }
        self.window.close();
    }

    fn emit_picker_paths(&self, paths: &[PathBuf]) {
        for p in paths {
            println!("{}", p.display());
        }
        self.picker_exit_code.set(0);
        self.picker_finished.set(true);
        self.window.close();
    }

    fn finish_picker_confirm(self: &Rc<Self>, filename_opt: Option<String>) {
        let selected = self.view.selected_paths();
        let loc = self.active_tab_location();
        match self.picker_mode {
            PickerMode::ChooseFile => {
                if selected.len() == 1 {
                    if selected[0].is_dir() {
                        self.navigate_to(selected[0].clone(), None, true);
                    } else {
                        self.emit_picker_paths(&[selected[0].clone()]);
                    }
                }
            }
            PickerMode::ChooseFiles => {
                let files: Vec<PathBuf> = selected.into_iter().filter(|p| !p.is_dir()).collect();
                if !files.is_empty() {
                    self.emit_picker_paths(&files);
                }
            }
            PickerMode::ChooseFolder => {
                if selected.len() == 1 && selected[0].is_dir() {
                    self.emit_picker_paths(&[selected[0].clone()]);
                } else if !is_virtual_path(&loc) {
                    self.emit_picker_paths(&[loc]);
                }
            }
            PickerMode::ChooseFolders => {
                let dirs: Vec<PathBuf> = selected.into_iter().filter(|p| p.is_dir()).collect();
                if !dirs.is_empty() {
                    self.emit_picker_paths(&dirs);
                } else if !is_virtual_path(&loc) {
                    self.emit_picker_paths(&[loc]);
                }
            }
            PickerMode::SaveFile => {
                if is_virtual_path(&loc) {
                    return;
                }
                let raw_name = filename_opt
                    .or_else(|| self.chrome.picker_filename())
                    .unwrap_or_default();
                let trimmed = raw_name.trim();
                if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains('/') {
                    dialogs::show_error_dialog(
                        Some(self.window.upcast_ref()),
                        &tr("Save"),
                        &tr("Name cannot be empty, '.' or '..', and cannot contain '/' or null characters."),
                    );
                    return;
                }
                let dest = loc.join(trimmed);
                if std::fs::symlink_metadata(&dest).is_ok() {
                    let iw = Rc::downgrade(self);
                    let dest_confirm = dest.clone();
                    dialogs::show_confirm_dialog(
                        Some(self.window.upcast_ref()),
                        &tr("Replace"),
                        &tr("A file with the same name already exists in this location. Replacing it will overwrite its current contents."),
                        &tr("Replace"),
                        true,
                        Box::new(move || {
                            if let Some(inner) = iw.upgrade() {
                                inner.emit_picker_paths(&[dest_confirm]);
                            }
                        }),
                    );
                } else {
                    self.emit_picker_paths(&[dest]);
                }
            }
            PickerMode::None => {}
        }
    }
}

/// Runs the in-process `--smoke-test` startup & UI verification routine on the GLib main loop.
pub fn run_smoke_test(app: &adw::Application, exit_code: Rc<Cell<u8>>) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_dir = std::env::temp_dir().join(format!("files-rs-smoke-{}-{stamp}", std::process::id()));
    if let Err(e) = std::fs::create_dir_all(temp_dir.join("folder_one")) {
        eprintln!("smoke-test: failed to create temp dir: {e}");
        exit_code.set(1);
        app.quit();
        return;
    }
    let _ = std::fs::write(temp_dir.join("alpha_note.txt"), b"hello files-rs smoke");
    let _ = std::fs::write(temp_dir.join("gamma.md"), b"# gamma");
    for i in 1..=60 {
        let _ = std::fs::write(temp_dir.join(format!("item_{i:02}.txt")), b"");
    }

    let mut opts = CliOptions::default();
    opts.smoke_test = true;
    opts.directory = Some(temp_dir.clone());

    let win = Rc::new(FinderWindow::new(app, &opts, Rc::clone(&exit_code)));
    win.present();

    let done = Rc::new(Cell::new(false));
    let stage = Rc::new(Cell::new(0u8));
    let wait_ticks = Rc::new(Cell::new(0u8));
    let expected_scroll = Rc::new(Cell::new(0.0_f64));

    // Timeout guard so smoke-test never hangs indefinitely
    {
        let app_to = app.clone();
        let exit_to = Rc::clone(&exit_code);
        let done_to = Rc::clone(&done);
        let dir_to = temp_dir.clone();
        glib::timeout_add_local_once(Duration::from_secs(15), move || {
            if !done_to.get() {
                eprintln!("smoke-test: timed out waiting for UI steps");
                let _ = std::fs::remove_dir_all(&dir_to);
                exit_to.set(1);
                app_to.quit();
            }
        });
    }

    let win_ref = Rc::clone(&win);
    let app_ref = app.clone();
    let exit_ref = Rc::clone(&exit_code);
    let done_ref = Rc::clone(&done);
    let temp_cleanup = temp_dir;
    glib::timeout_add_local(Duration::from_millis(80), move || {
        if done_ref.get() {
            return glib::ControlFlow::Break;
        }
        let fail = |msg: String| {
            eprintln!("smoke-test: {msg}");
            exit_ref.set(1);
            done_ref.set(true);
            let _ = std::fs::remove_dir_all(&temp_cleanup);
            app_ref.quit();
            glib::ControlFlow::Break
        };
        let inner = &win_ref.inner;
        match stage.get() {
            0 => {
                // Verify window title & sidebar population
                let title = win_ref
                    .window
                    .title()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if title.trim().is_empty() {
                    return fail("window title is empty".to_string());
                }
                let titles = inner.sidebar.debug_row_titles();
                for expected in [
                    tr("Recents"),
                    tr("Desktop"),
                    tr("Documents"),
                    tr("Downloads"),
                    tr("Add Cloud Account…"),
                    tr("Applications"),
                    tr("Home"),
                    tr("Computer"),
                    tr("Trash"),
                    tr("Red"),
                ] {
                    if !titles.iter().any(|t| t == expected.as_ref()) {
                        return fail(format!("missing sidebar entry {expected:?}"));
                    }
                }
                let _ = finder_model::load_gtk_bookmarks();
                let _ = finder_model::scan_cloud_drives(&user_dirs().home);
                let _ = inner.sidebar.volumes();
                inner.set_view_mode(ViewMode::Icons);
                stage.set(1);
            }
            1 => {
                // Wait for initial Icons view population & vertical overflow
                let entries = inner.view.entries();
                if entries.len() >= 63 {
                    if inner.view.mode() != ViewMode::Icons {
                        inner.set_view_mode(ViewMode::Icons);
                    }
                    if let Some(vadj) = inner.view.active_vadjustment() {
                        if vadj.upper() > vadj.page_size() {
                            inner.chrome.set_search_open(true, true);
                            vadj.set_value(0.0);
                            stage.set(2);
                        }
                    }
                }
            }
            2 => {
                if let Some(first_path) = inner.view.entries().first().map(|e| e.path.clone()) {
                    inner.view.focus_active();
                    inner.view.set_selected_paths(&[first_path]);
                    wait_ticks.set(0);
                    stage.set(3);
                }
            }
            3 => {
                let ticks = wait_ticks.get().saturating_add(1);
                wait_ticks.set(ticks);
                if ticks >= 3 {
                    if let Some(vadj) = inner.view.active_vadjustment() {
                        if vadj.value() > 1.0 {
                            return fail(format!(
                                "Icons view scrolled downward on select: vadj={}",
                                vadj.value()
                            ));
                        }
                    }
                    // Exercise marquee multi-selection, toggle, and blank-area clear in Icons view
                    let all_rect = crate::views::common::MarqueeRect::from_points(0.0, 0.0, 500.0, 220.0);
                    inner.view.select_in_marquee_rect(
                        all_rect,
                        &[],
                        crate::views::common::MarqueeMode::Replace,
                    );
                    let icons_sel = inner.view.selected_paths();
                    if icons_sel.len() < 2 {
                        return fail(format!(
                            "Icons view marquee selected {} items, expected >= 2",
                            icons_sel.len()
                        ));
                    }
                    let sub_rect = crate::views::common::MarqueeRect::from_points(0.0, 0.0, 120.0, 120.0);
                    inner.view.select_in_marquee_rect(
                        sub_rect,
                        &icons_sel,
                        crate::views::common::MarqueeMode::Toggle,
                    );
                    let toggled_sel = inner.view.selected_paths();
                    if toggled_sel.len() >= icons_sel.len() {
                        return fail(format!(
                            "Icons view marquee toggle did not deselect subset: before={}, after={}",
                            icons_sel.len(),
                            toggled_sel.len()
                        ));
                    }
                    let empty_rect =
                        crate::views::common::MarqueeRect::from_points(9999.0, 9999.0, 10020.0, 10020.0);
                    inner.view.select_in_marquee_rect(
                        empty_rect,
                        &toggled_sel,
                        crate::views::common::MarqueeMode::Replace,
                    );
                    if !inner.view.selected_paths().is_empty() {
                        return fail("Icons view empty marquee did not clear selection".to_string());
                    }
                    inner.chrome.set_search_open(false, false);
                    inner.set_view_mode(ViewMode::List);
                    if inner.view.mode() != ViewMode::List {
                        return fail("failed to switch to List view".to_string());
                    }
                    stage.set(4);
                }
            }
            4 => {
                if let Some(vadj) = inner.view.active_vadjustment() {
                    if vadj.upper() > vadj.page_size() {
                        inner.chrome.set_search_open(true, true);
                        vadj.set_value(0.0);
                        stage.set(5);
                    }
                }
            }
            5 => {
                if let Some(first_path) = inner.view.entries().first().map(|e| e.path.clone()) {
                    inner.view.focus_active();
                    inner.view.set_selected_paths(&[first_path]);
                    wait_ticks.set(0);
                    stage.set(6);
                }
            }
            6 => {
                let ticks = wait_ticks.get().saturating_add(1);
                wait_ticks.set(ticks);
                if ticks >= 3 {
                    if let Some(vadj) = inner.view.active_vadjustment() {
                        if vadj.value() > 1.0 {
                            return fail(format!(
                                "List view scrolled downward on select: vadj={}",
                                vadj.value()
                            ));
                        }
                        let list_rect =
                            crate::views::common::MarqueeRect::from_points(0.0, 0.0, 500.0, 120.0);
                        inner.view.select_in_marquee_rect(
                            list_rect,
                            &[],
                            crate::views::common::MarqueeMode::Replace,
                        );
                        let list_sel = inner.view.selected_paths();
                        if list_sel.len() < 2 {
                            return fail(format!(
                                "List view marquee selected {} items, expected >= 2",
                                list_sel.len()
                            ));
                        }
                        inner.view.set_selected_paths(&[]);
                        let max_scroll = (vadj.upper() - vadj.page_size()).max(0.0);
                        let target_scroll = 200.0_f64.min(max_scroll);
                        vadj.set_value(target_scroll);
                        expected_scroll.set(target_scroll);
                        stage.set(7);
                    }
                }
            }
            7 => {
                let entries = inner.view.entries();
                if let Some(vadj) = inner.view.active_vadjustment() {
                    let target_scroll = expected_scroll.get();
                    let offset = (vadj.page_size() * 0.4).max(30.0);
                    let row_idx = ((target_scroll + offset) / 25.0)
                        .floor()
                        .max(0.0) as usize;
                    let row_idx = row_idx.min(entries.len().saturating_sub(1));
                    inner
                        .view
                        .set_selected_paths(&[entries[row_idx].path.clone()]);
                    wait_ticks.set(0);
                    stage.set(8);
                }
            }
            8 => {
                let ticks = wait_ticks.get().saturating_add(1);
                wait_ticks.set(ticks);
                if ticks >= 2 {
                    if let Some(vadj) = inner.view.active_vadjustment() {
                        let target_scroll = expected_scroll.get();
                        if (vadj.value() - target_scroll).abs() > 1.0 {
                            return fail(format!(
                                "List view ensure_widget_visible_v jumped when selecting visible row: vadj={}, expected={target_scroll}",
                                vadj.value()
                            ));
                        }
                    }
                    inner.chrome.set_search_open(false, false);
                    inner.set_view_mode(ViewMode::Columns);
                    if inner.view.mode() != ViewMode::Columns {
                        return fail("failed to switch to Columns view".to_string());
                    }
                    stage.set(9);
                }
            }
            9 => {
                if let Some(vadj) = inner.view.active_vadjustment() {
                    if vadj.upper() > vadj.page_size() {
                        inner.chrome.set_search_open(true, true);
                        vadj.set_value(0.0);
                        stage.set(10);
                    }
                }
            }
            10 => {
                if let Some(first_path) = inner.view.entries().first().map(|e| e.path.clone()) {
                    inner.view.focus_active();
                    inner.view.set_selected_paths(&[first_path]);
                    wait_ticks.set(0);
                    stage.set(11);
                }
            }
            11 => {
                let ticks = wait_ticks.get().saturating_add(1);
                wait_ticks.set(ticks);
                if ticks >= 3 {
                    if let Some(vadj) = inner.view.active_vadjustment() {
                        if vadj.value() > 1.0 {
                            return fail(format!(
                                "Columns view scrolled downward on select: vadj={}",
                                vadj.value()
                            ));
                        }
                    }
                    let col_rect =
                        crate::views::common::MarqueeRect::from_points(0.0, 0.0, 220.0, 120.0);
                    inner.view.select_in_marquee_rect(
                        col_rect,
                        &[],
                        crate::views::common::MarqueeMode::Replace,
                    );
                    let col_sel = inner.view.selected_paths();
                    if col_sel.len() < 2 {
                        return fail(format!(
                            "Columns view marquee selected {} items, expected >= 2",
                            col_sel.len()
                        ));
                    }
                    inner.view.set_selected_paths(&[]);
                    inner.chrome.set_search_open(false, false);
                    inner.set_view_mode(ViewMode::Icons);
                    if inner.view.mode() != ViewMode::Icons {
                        return fail("failed to switch back to Icons view".to_string());
                    }
                    inner.chrome.set_search_open(true, false);
                    inner.handle_search_input("alpha_note".to_string(), false);
                    stage.set(12);
                }
            }
            12 => {
                let entries = inner.view.entries();
                if entries.len() == 1 && entries[0].name == "alpha_note.txt" {
                    inner.chrome.set_search_open(false, false);
                    inner.close_search();
                    stage.set(13);
                }
            }
            13 => {
                if inner.view.entries().len() >= 63 {
                    // 1. Context menu actions must still fire synchronously after popdown()
                    inner.view.set_selected_paths(&[]);
                    inner.handle_context_menu(
                        Vec::new(),
                        24.0,
                        24.0,
                        inner.view.widget().clone(),
                    );
                    let Some(popover) = inner.context_popover.borrow().clone() else {
                        return fail("context menu popover was not created".to_string());
                    };
                    if popover.parent().as_ref() != Some(inner.view.widget()) {
                        return fail("context menu popover was not parented to stable view widget".to_string());
                    }
                    popover.popdown();
                    if popover.activate_action("win.select-all", None).is_err() {
                        return fail("win.select-all failed after popover.popdown()".to_string());
                    }
                    if inner.view.selected_paths().len() < 63 {
                        return fail(format!(
                            "win.select-all selected {} items, expected >= 63",
                            inner.view.selected_paths().len()
                        ));
                    }

                    // 2. Folder creation + Copy/Paste
                    if let Err(e) = finder_ops::create_new_folder(&temp_cleanup, "smoke_created") {
                        return fail(format!("create_new_folder failed: {e}"));
                    }
                    inner.view.set_selected_paths(&[temp_cleanup.join("alpha_note.txt")]);
                    inner.cmd_copy(ClipboardMode::Copy);
                    inner.view.set_selected_paths(&[temp_cleanup.join("folder_one")]);
                    inner.cmd_paste();
                    wait_ticks.set(0);
                    stage.set(14);
                }
            }
            14 => {
                let copied_dst = temp_cleanup.join("folder_one/alpha_note.txt");
                if !inner.op_running.get() && copied_dst.is_file() {
                    if !temp_cleanup.join("smoke_created").is_dir() {
                        return fail("smoke_created folder missing".to_string());
                    }
                    // 3. Move operation (mirrors DnD drop)
                    inner.start_transfer_op(
                        vec![temp_cleanup.join("gamma.md")],
                        temp_cleanup.join("folder_one"),
                        false,
                    );
                    stage.set(15);
                } else {
                    let ticks = wait_ticks.get().saturating_add(1);
                    wait_ticks.set(ticks);
                    if ticks > 80 {
                        return fail("timed out waiting for copy/paste op".to_string());
                    }
                }
            }
            15 => {
                let moved_src = temp_cleanup.join("gamma.md");
                let moved_dst = temp_cleanup.join("folder_one/gamma.md");
                if !inner.op_running.get() && moved_dst.is_file() && !moved_src.exists() {
                    // 4. Rename operation
                    inner.perform_rename(moved_dst.clone(), "gamma_renamed.md".to_string());
                    let renamed_dst = temp_cleanup.join("folder_one/gamma_renamed.md");
                    if !renamed_dst.is_file() || moved_dst.exists() {
                        return fail("perform_rename did not rename file on disk".to_string());
                    }
                    // 5. Verify embedded terminal drawer open, op log capture, drag resize, expand invariants
                    if inner.terminal_pane.op_log_count() == 0 {
                        return fail("terminal op log recorded 0 entries after file operations".to_string());
                    }
                    if inner.terminal_pane.header_computes_vexpand() {
                        return fail("terminal header must not compute vexpand=true".to_string());
                    }
                    if !inner.terminal_pane.body_computes_vexpand() {
                        return fail("terminal body must compute vexpand=true".to_string());
                    }
                    inner.set_terminal_visible(true);
                    if !inner.terminal_pane.widget().is_visible() {
                        return fail("embedded terminal pane did not become visible".to_string());
                    }
                    inner.adjust_terminal_height_by_drag(-120.0);
                    wait_ticks.set(0);
                    stage.set(16);
                } else {
                    let ticks = wait_ticks.get().saturating_add(1);
                    wait_ticks.set(ticks);
                    if ticks > 120 {
                        return fail("timed out waiting for move op".to_string());
                    }
                }
            }
            16 => {
                let ticks = wait_ticks.get().saturating_add(1);
                wait_ticks.set(ticks);
                if ticks >= 2 {
                    let header_h = inner.terminal_pane.header_height();
                    let body_h = inner.terminal_pane.body_height();
                    if header_h <= 0 || header_h > 48 {
                        return fail(format!(
                            "terminal header expanded unexpectedly after drag resize: header_h={header_h}, body_h={body_h}"
                        ));
                    }
                    if body_h <= header_h * 2 {
                        return fail(format!(
                            "terminal body did not receive dragged height: header_h={header_h}, body_h={body_h}"
                        ));
                    }
                    // Switch to Activity Log mode and verify rows + filtering
                    inner.terminal_pane.set_mode(TerminalPaneMode::Log);
                    wait_ticks.set(0);
                    stage.set(17);
                }
            }
            17 => {
                let ticks = wait_ticks.get().saturating_add(1);
                wait_ticks.set(ticks);
                if ticks >= 2 {
                    if inner.terminal_pane.is_shell_visible() || !inner.terminal_pane.is_log_visible() {
                        return fail("Activity Log mode visibility mismatch".to_string());
                    }
                    if inner.terminal_pane.log_width() <= 200 {
                        return fail(format!(
                            "Activity Log pane width too small: {}",
                            inner.terminal_pane.log_width()
                        ));
                    }
                    if inner.terminal_pane.visible_log_row_count() == 0 {
                        return fail("Activity Log mode showed 0 rows".to_string());
                    }
                    inner.terminal_pane.set_log_filter(LogFilter::FileOp);
                    if inner.terminal_pane.visible_log_row_count() == 0 {
                        return fail("Activity Log FileOp filter showed 0 rows".to_string());
                    }
                    inner.terminal_pane.set_log_filter(LogFilter::All);
                    // Switch to Split mode and verify both panes allocate real widths
                    inner.terminal_pane.set_mode(TerminalPaneMode::Split);
                    wait_ticks.set(0);
                    stage.set(18);
                }
            }
            18 => {
                let ticks = wait_ticks.get().saturating_add(1);
                wait_ticks.set(ticks);
                if ticks >= 2 {
                    if !inner.terminal_pane.is_shell_visible()
                        || !inner.terminal_pane.is_log_visible()
                        || !inner.terminal_pane.has_split_open_class()
                    {
                        return fail("Split mode visibility/css mismatch".to_string());
                    }
                    let sw = inner.terminal_pane.shell_width();
                    let lw = inner.terminal_pane.log_width();
                    if sw < 150 || lw < 150 {
                        return fail(format!(
                            "Split mode panes too narrow: shell_w={sw}, log_w={lw}"
                        ));
                    }
                    inner.terminal_pane.set_mode(TerminalPaneMode::Shell);
                    if !inner.terminal_pane.is_shell_visible() || inner.terminal_pane.is_log_visible() {
                        return fail("Shell mode did not hide Activity Log".to_string());
                    }
                    inner.set_terminal_visible(false);
                    if inner.terminal_pane.widget().is_visible() {
                        return fail("embedded terminal pane did not hide on toggle".to_string());
                    }
                    inner.terminal_pane.terminate();
                    done_ref.set(true);
                    exit_ref.set(0);
                    win_ref.window.close();
                    let _ = std::fs::remove_dir_all(&temp_cleanup);
                    app_ref.quit();
                    return glib::ControlFlow::Break;
                }
            }
            _ => {}
        }
        glib::ControlFlow::Continue
    });
}
