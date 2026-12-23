pub mod columns_view;
pub mod common;
pub mod icons_view;
pub mod list_view;
pub mod preview_pane;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use finder_model::{sort_entries, FileEntry, SortKey, SortOptions, SortOrder, TagManager, ViewMode};
use finder_preview::PreviewCache;
use gtk::prelude::*;

use self::columns_view::ColumnsView;
use self::icons_view::IconsView;
use self::list_view::ListView;
use self::preview_pane::PreviewInspector;

#[derive(Clone)]
pub struct ViewHostCallbacks {
    pub on_navigate: Rc<dyn Fn(PathBuf)>,
    pub on_open: Rc<dyn Fn(PathBuf)>,
    pub on_selection_changed: Rc<dyn Fn(Vec<PathBuf>)>,
    pub on_context_menu: Rc<dyn Fn(Vec<PathBuf>, f64, f64, gtk::Widget)>,
    pub on_rename: Rc<dyn Fn(PathBuf, String)>,
    pub on_drop_files: Rc<dyn Fn(Vec<PathBuf>, PathBuf, bool)>,
    pub on_sort_requested: Rc<dyn Fn(SortKey)>,
}

struct ViewContainerInner {
    stack: gtk::Stack,
    icons: Rc<IconsView>,
    list: Rc<ListView>,
    columns: Rc<ColumnsView>,
    outer_preview: Rc<PreviewInspector>,
    tags: Rc<RefCell<TagManager>>,
    mode: Cell<ViewMode>,
    preview_visible: Cell<bool>,
    current_dir: RefCell<PathBuf>,
    cached_entries: RefCell<Vec<FileEntry>>,
    sort_options: RefCell<SortOptions>,
    dirty_icons: Cell<bool>,
    dirty_list: Cell<bool>,
    dirty_columns: Cell<bool>,
    _theme_handles: RefCell<Vec<gio::Settings>>,
}

impl ViewContainerInner {
    fn sync_mode_if_dirty(&self, mode: ViewMode) {
        let dir = self.current_dir.borrow().clone();
        let entries = self.cached_entries.borrow().clone();
        match mode {
            ViewMode::Icons if self.dirty_icons.replace(false) => {
                self.icons.set_entries(&dir, entries, false);
            }
            ViewMode::List if self.dirty_list.replace(false) => {
                self.list.set_entries(&dir, entries, false);
            }
            ViewMode::Columns if self.dirty_columns.replace(false) => {
                self.columns.set_entries(&dir, entries, false);
            }
            _ => {}
        }
    }

    fn selected_entries_for_preview(&self) -> Vec<FileEntry> {
        let paths = match self.mode.get() {
            ViewMode::Icons => self.icons.selected_paths(),
            ViewMode::List => self.list.selected_paths(),
            ViewMode::Columns => self.columns.selected_paths(),
        };
        if paths.is_empty() {
            return Vec::new();
        }
        let sel_set: HashSet<PathBuf> = paths.into_iter().collect();
        match self.mode.get() {
            ViewMode::Icons => self
                .icons
                .entries()
                .into_iter()
                .filter(|e| sel_set.contains(&e.path))
                .collect(),
            ViewMode::List => sel_set
                .iter()
                .filter_map(|p| self.list.entry_for_path(p))
                .collect(),
            ViewMode::Columns => self
                .columns
                .primary_entry()
                .map(|e| vec![e])
                .unwrap_or_default(),
        }
    }

    fn sync_outer_preview(&self) {
        let show = self.preview_visible.get() && self.mode.get() != ViewMode::Columns;
        self.outer_preview.root.set_visible(show);
        if show {
            let entries = self.selected_entries_for_preview();
            self.outer_preview.update_selection(&entries);
        }
    }

    fn refresh_tags(&self) {
        {
            let mut mgr = self.tags.borrow_mut();
            for entry in self.cached_entries.borrow_mut().iter_mut() {
                entry.tags = mgr.tags_for(&entry.path);
            }
        }
        match self.mode.get() {
            ViewMode::Icons => {
                self.icons.refresh_tags();
                self.dirty_list.set(true);
                self.dirty_columns.set(true);
            }
            ViewMode::List => {
                self.list.refresh_tags();
                self.dirty_icons.set(true);
                self.dirty_columns.set(true);
            }
            ViewMode::Columns => {
                self.columns.refresh_tags();
                self.dirty_icons.set(true);
                self.dirty_list.set(true);
            }
        }
        self.sync_outer_preview();
    }

    fn refresh_theme(&self) {
        match self.mode.get() {
            ViewMode::Icons => {
                self.icons.refresh_theme();
                self.dirty_list.set(true);
                self.dirty_columns.set(true);
            }
            ViewMode::List => {
                self.list.refresh_theme();
                self.dirty_icons.set(true);
                self.dirty_columns.set(true);
            }
            ViewMode::Columns => {
                self.columns.refresh_theme();
                self.dirty_icons.set(true);
                self.dirty_list.set(true);
            }
        }
        if self.preview_visible.get() && self.mode.get() != ViewMode::Columns {
            self.outer_preview.refresh_theme();
        }
    }
}

pub struct FinderViewContainer {
    pub root: gtk::Box,
    inner: Rc<ViewContainerInner>,
}

impl FinderViewContainer {
    pub fn new(
        preview_cache: Rc<PreviewCache>,
        tags: Rc<RefCell<TagManager>>,
        callbacks: ViewHostCallbacks,
    ) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let stack = gtk::Stack::new();
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        stack.set_transition_type(gtk::StackTransitionType::None);

        let inner_slot: Rc<RefCell<Option<Rc<ViewContainerInner>>>> = Rc::new(RefCell::new(None));

        let wrapped_callbacks = {
            let host_sel = Rc::clone(&callbacks.on_selection_changed);
            let slot_sel = Rc::clone(&inner_slot);
            ViewHostCallbacks {
                on_navigate: Rc::clone(&callbacks.on_navigate),
                on_open: Rc::clone(&callbacks.on_open),
                on_selection_changed: Rc::new(move |paths| {
                    if let Some(ref inner) = *slot_sel.borrow() {
                        inner.sync_outer_preview();
                    }
                    host_sel(paths);
                }),
                on_context_menu: Rc::clone(&callbacks.on_context_menu),
                on_rename: Rc::clone(&callbacks.on_rename),
                on_drop_files: Rc::clone(&callbacks.on_drop_files),
                on_sort_requested: Rc::clone(&callbacks.on_sort_requested),
            }
        };

        let on_tags_changed: Rc<dyn Fn()> = {
            let slot_tags = Rc::clone(&inner_slot);
            Rc::new(move || {
                if let Some(ref inner) = *slot_tags.borrow() {
                    inner.refresh_tags();
                }
            })
        };

        let icons = IconsView::new(
            Rc::clone(&preview_cache),
            Rc::clone(&tags),
            wrapped_callbacks.clone(),
        );
        let list = ListView::new(
            Rc::clone(&preview_cache),
            Rc::clone(&tags),
            wrapped_callbacks.clone(),
        );
        let columns = ColumnsView::new(
            Rc::clone(&preview_cache),
            Rc::clone(&tags),
            wrapped_callbacks.clone(),
            Rc::clone(&on_tags_changed),
        );
        let outer_preview = PreviewInspector::new(
            Rc::clone(&preview_cache),
            Rc::clone(&tags),
            callbacks,
            on_tags_changed,
        );
        outer_preview.root.set_visible(false);

        stack.add_named(&icons.root, Some("icons"));
        stack.add_named(&list.root, Some("list"));
        stack.add_named(&columns.root, Some("columns"));
        stack.set_visible_child_name("icons");

        root.append(&stack);
        root.append(&outer_preview.root);

        let inner = Rc::new(ViewContainerInner {
            stack,
            icons,
            list,
            columns,
            outer_preview,
            tags,
            mode: Cell::new(ViewMode::Icons),
            preview_visible: Cell::new(false),
            current_dir: RefCell::new(PathBuf::from("/")),
            cached_entries: RefCell::new(Vec::new()),
            sort_options: RefCell::new(SortOptions::default()),
            dirty_icons: Cell::new(false),
            dirty_list: Cell::new(true),
            dirty_columns: Cell::new(true),
            _theme_handles: RefCell::new(Vec::new()),
        });
        *inner_slot.borrow_mut() = Some(Rc::clone(&inner));

        {
            let inner_weak = Rc::downgrade(&inner);
            let handles = crate::glass::connect_theme_changed(move || {
                if let Some(inner) = inner_weak.upgrade() {
                    inner.refresh_theme();
                }
            });
            *inner._theme_handles.borrow_mut() = handles;
        }

        Self { root, inner }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.root.upcast_ref()
    }

    pub fn set_mode(&self, mode: ViewMode) {
        let prev_mode = self.inner.mode.get();
        if prev_mode == mode {
            return;
        }
        let prev_sel = self.selected_paths();
        self.inner.mode.set(mode);
        self.inner.sync_mode_if_dirty(mode);

        let name = match mode {
            ViewMode::Icons => "icons",
            ViewMode::List => "list",
            ViewMode::Columns => "columns",
        };
        self.inner.stack.set_visible_child_name(name);
        self.set_selected_paths(&prev_sel);
        self.inner
            .columns
            .set_preview_always_visible(self.inner.preview_visible.get());
        self.inner.sync_outer_preview();
    }

    pub fn mode(&self) -> ViewMode {
        self.inner.mode.get()
    }

    pub fn set_icon_size(&self, px: u32) {
        self.inner.icons.set_icon_size(px);
    }

    pub fn set_sort_options(&self, sort: SortOptions) {
        *self.inner.sort_options.borrow_mut() = sort.clone();
        sort_entries(&mut self.inner.cached_entries.borrow_mut(), &sort);
        self.inner.list.set_sort_options(sort.clone());
        match self.inner.mode.get() {
            ViewMode::Icons => {
                self.inner.icons.set_sort_options(&sort);
                self.inner.columns.set_sort_options_only(sort);
                self.inner.dirty_columns.set(true);
            }
            ViewMode::List => {
                self.inner.columns.set_sort_options_only(sort);
                self.inner.dirty_icons.set(true);
                self.inner.dirty_columns.set(true);
            }
            ViewMode::Columns => {
                self.inner.columns.set_sort_options(sort);
                self.inner.dirty_icons.set(true);
            }
        }
        self.inner.sync_outer_preview();
    }

    pub fn set_sort_indicator(&self, key: SortKey, order: SortOrder) {
        self.inner.list.set_sort_indicator(key, order);
    }

    pub fn set_entries(&self, dir: &Path, entries: Vec<FileEntry>, preserve_scroll: bool) {
        *self.inner.current_dir.borrow_mut() = dir.to_path_buf();
        *self.inner.cached_entries.borrow_mut() = entries.clone();

        match self.inner.mode.get() {
            ViewMode::Icons => {
                self.inner.icons.set_entries(dir, entries, preserve_scroll);
                self.inner.dirty_icons.set(false);
                self.inner.dirty_list.set(true);
                self.inner.dirty_columns.set(true);
            }
            ViewMode::List => {
                self.inner.list.set_entries(dir, entries, preserve_scroll);
                self.inner.dirty_list.set(false);
                self.inner.dirty_icons.set(true);
                self.inner.dirty_columns.set(true);
            }
            ViewMode::Columns => {
                self.inner.columns.set_entries(dir, entries, preserve_scroll);
                self.inner.dirty_columns.set(false);
                self.inner.dirty_icons.set(true);
                self.inner.dirty_list.set(true);
            }
        }
        self.inner.sync_outer_preview();
    }

    pub fn entries(&self) -> Vec<FileEntry> {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.entries(),
            ViewMode::List => self.inner.list.entries(),
            ViewMode::Columns => self.inner.columns.entries(),
        }
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.selected_paths(),
            ViewMode::List => self.inner.list.selected_paths(),
            ViewMode::Columns => self.inner.columns.selected_paths(),
        }
    }

    pub fn active_directory(&self) -> Option<PathBuf> {
        match self.inner.mode.get() {
            ViewMode::Columns => self.inner.columns.active_directory(),
            ViewMode::Icons | ViewMode::List => None,
        }
    }

    pub fn set_selected_paths(&self, paths: &[PathBuf]) {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.set_selected_paths(paths),
            ViewMode::List => self.inner.list.set_selected_paths(paths),
            ViewMode::Columns => self.inner.columns.set_selected_paths(paths),
        }
        self.inner.sync_outer_preview();
    }

    pub fn select_in_marquee_rect(
        &self,
        rect: common::MarqueeRect,
        initial: &[PathBuf],
        mode: common::MarqueeMode,
    ) -> bool {
        let changed = match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.select_in_marquee_rect(rect, initial, mode),
            ViewMode::List => self.inner.list.select_in_marquee_rect(rect, initial, mode),
            ViewMode::Columns => self
                .inner
                .columns
                .select_in_marquee_rect(rect, initial, mode),
        };
        if changed {
            self.inner.sync_outer_preview();
        }
        changed
    }

    pub fn select_all(&self) {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.select_all(),
            ViewMode::List => self.inner.list.select_all(),
            ViewMode::Columns => self.inner.columns.select_all(),
        }
    }

    pub fn step_selection(&self, delta: i32) -> Option<FileEntry> {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.step_selection(delta),
            ViewMode::List => self.inner.list.step_selection(delta),
            ViewMode::Columns => self.inner.columns.step_selection(delta),
        }
    }

    pub fn primary_entry(&self) -> Option<FileEntry> {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.primary_entry(),
            ViewMode::List => self.inner.list.primary_entry(),
            ViewMode::Columns => self.inner.columns.primary_entry(),
        }
    }

    pub fn begin_rename(&self, path: &Path) {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.begin_rename(path),
            ViewMode::List => self.inner.list.begin_rename(path),
            ViewMode::Columns => self.inner.columns.begin_rename(path),
        }
    }

    pub fn refresh_tags(&self) {
        self.inner.refresh_tags();
    }

    pub fn focus_active(&self) {
        match self.inner.mode.get() {
            ViewMode::Icons => self.inner.icons.focus_active(),
            ViewMode::List => self.inner.list.focus_active(),
            ViewMode::Columns => self.inner.columns.focus_active(),
        }
    }

    pub fn active_vadjustment(&self) -> Option<gtk::Adjustment> {
        match self.inner.mode.get() {
            ViewMode::Icons => Some(self.inner.icons.vadjustment()),
            ViewMode::List => Some(self.inner.list.vadjustment()),
            ViewMode::Columns => self.inner.columns.active_vadjustment(),
        }
    }

    pub fn set_preview_pane_visible(&self, visible: bool) {
        self.inner.preview_visible.set(visible);
        self.inner.columns.set_preview_always_visible(visible);
        self.inner.sync_outer_preview();
    }
}
