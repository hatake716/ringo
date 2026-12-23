use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use finder_model::{
    list_directory, sort_entries, tr, FileEntry, SortKey, SortOptions, SortOrder, TagManager,
};
use finder_preview::PreviewCache;
use gtk::prelude::*;

use crate::artwork::{self, VectorIcon};
use crate::glass;

use super::common::{
    apply_click_selection, apply_entry_artwork, apply_marquee_selection,
    apply_right_click_selection, apply_row_selection_classes, attach_dir_drop_target,
    attach_file_drag_source, connect_emphasis_watcher, create_rubberband_overlay,
    disable_viewport_scroll_to_focus, ensure_widget_visible_v, find_typeahead_match,
    invalidate_view_thumbnails, is_view_emphasized, make_artwork_picture, muted_chevron_color,
    next_view_id, populate_tag_dots, save_and_restore_scroll_v, selected_chevron_color,
    set_picture_texture, start_inline_rename, step_selection, view_scale,
    widget_at_point_has_ancestor, MarqueeMode, MarqueeRect, RubberbandCallbacks,
    RubberbandController, SelectionState, TypeAheadState,
};
use super::ViewHostCallbacks;

#[derive(Debug, Clone)]
pub struct FlatTreeRow {
    pub entry: FileEntry,
    pub depth: usize,
    pub expanded: bool,
    pub loaded_children: Option<Vec<FlatTreeRow>>,
}

#[derive(Debug, Clone)]
pub struct VisibleTreeItem {
    pub entry: FileEntry,
    pub depth: usize,
    pub expanded: bool,
    pub parent_path: Option<PathBuf>,
}

pub fn build_tree_roots(entries: Vec<FileEntry>) -> Vec<FlatTreeRow> {
    entries
        .into_iter()
        .map(|entry| FlatTreeRow {
            entry,
            depth: 0,
            expanded: false,
            loaded_children: None,
        })
        .collect()
}

pub fn flatten_tree(roots: &[FlatTreeRow]) -> Vec<VisibleTreeItem> {
    fn walk(nodes: &[FlatTreeRow], parent: Option<&Path>, out: &mut Vec<VisibleTreeItem>) {
        for node in nodes {
            out.push(VisibleTreeItem {
                entry: node.entry.clone(),
                depth: node.depth,
                expanded: node.expanded,
                parent_path: parent.map(Path::to_path_buf),
            });
            if node.expanded {
                if let Some(ref children) = node.loaded_children {
                    walk(children, Some(&node.entry.path), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(roots, None, &mut out);
    out
}

pub fn set_tree_node_expanded<F>(
    nodes: &mut [FlatTreeRow],
    target: &Path,
    expand: bool,
    load_children: &mut F,
) -> bool
where
    F: FnMut(&Path) -> Vec<FileEntry>,
{
    for node in nodes.iter_mut() {
        if node.entry.path == target {
            if !node.entry.is_dir || node.expanded == expand {
                return false;
            }
            if expand {
                let child_entries = load_children(&node.entry.path);
                let depth = node.depth + 1;
                node.loaded_children = Some(
                    child_entries
                        .into_iter()
                        .map(|entry| FlatTreeRow {
                            entry,
                            depth,
                            expanded: false,
                            loaded_children: None,
                        })
                        .collect(),
                );
                node.expanded = true;
            } else {
                node.expanded = false;
            }
            return true;
        }
        if node.expanded {
            if let Some(ref mut children) = node.loaded_children {
                if set_tree_node_expanded(children, target, expand, load_children) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn sort_tree_nodes(nodes: &mut Vec<FlatTreeRow>, sort: &SortOptions) {
    let mut entries: Vec<FileEntry> = nodes.iter().map(|n| n.entry.clone()).collect();
    sort_entries(&mut entries, sort);
    let mut old_nodes: Vec<FlatTreeRow> = std::mem::take(nodes);
    for entry in entries {
        if let Some(pos) = old_nodes.iter().position(|n| n.entry.path == entry.path) {
            let mut node = old_nodes.remove(pos);
            if let Some(ref mut children) = node.loaded_children {
                sort_tree_nodes(children, sort);
            }
            nodes.push(node);
        }
    }
    for mut leftover in old_nodes {
        if let Some(ref mut children) = leftover.loaded_children {
            sort_tree_nodes(children, sort);
        }
        nodes.push(leftover);
    }
}

fn find_node<'a>(nodes: &'a [FlatTreeRow], target: &Path) -> Option<&'a FlatTreeRow> {
    for n in nodes {
        if n.entry.path == target {
            return Some(n);
        }
        if let Some(ref children) = n.loaded_children {
            if let Some(found) = find_node(children, target) {
                return Some(found);
            }
        }
    }
    None
}

fn refresh_tree_tags(nodes: &mut [FlatTreeRow], mgr: &mut TagManager) {
    for n in nodes.iter_mut() {
        n.entry.tags = mgr.tags_for(&n.entry.path);
        if let Some(ref mut children) = n.loaded_children {
            refresh_tree_tags(children, mgr);
        }
    }
}

struct HeaderColWidgets {
    key: SortKey,
    label: gtk::Label,
    arrow: gtk::Picture,
}

struct ListRowWidgets {
    row_idx: usize,
    path: PathBuf,
    list_row: gtk::ListBoxRow,
    disclosure_pic: Option<gtk::Picture>,
    expanded: bool,
    icon_pic: gtk::Picture,
    name_slot: gtk::Box,
    label: gtk::Label,
    tags_box: gtk::Box,
    is_hidden: bool,
}

pub struct ListView {
    pub root: gtk::Box,
    scrolled: gtk::ScrolledWindow,
    canvas_box: gtk::Box,
    list_box: gtk::ListBox,
    header_cols: RefCell<Vec<HeaderColWidgets>>,
    preview_cache: Rc<PreviewCache>,
    tags: Rc<RefCell<TagManager>>,
    callbacks: ViewHostCallbacks,
    current_dir: RefCell<PathBuf>,
    sort_options: RefCell<SortOptions>,
    tree_roots: RefCell<Vec<FlatTreeRow>>,
    visible_items: RefCell<Vec<VisibleTreeItem>>,
    expanded_paths: RefCell<HashSet<PathBuf>>,
    rows: RefCell<Vec<ListRowWidgets>>,
    selection: RefCell<SelectionState>,
    typeahead: RefCell<TypeAheadState>,
    renaming: Rc<Cell<bool>>,
    active_rename_cancel: RefCell<Option<Rc<dyn Fn()>>>,
    deferred_collapse: Rc<RefCell<Option<PathBuf>>>,
    rubberband: RefCell<Option<RubberbandController>>,
    view_id: u64,
    generation: Cell<u64>,
}

impl ListView {
    pub fn new(
        preview_cache: Rc<PreviewCache>,
        tags: Rc<RefCell<TagManager>>,
        callbacks: ViewHostCallbacks,
    ) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.add_css_class("finder-view-canvas");

        let (header_bar, header_cols) = Self::build_header_bar(&callbacks.on_sort_requested);
        root.append(&header_bar);

        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_hexpand(true);
        scrolled.set_vexpand(true);

        let canvas_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        canvas_box.set_hexpand(true);
        canvas_box.set_vexpand(true);

        let list_box = gtk::ListBox::new();
        list_box.set_selection_mode(gtk::SelectionMode::None);
        list_box.set_activate_on_single_click(false);
        list_box.set_valign(gtk::Align::Start);
        list_box.set_hexpand(true);
        list_box.set_focusable(true);
        list_box.set_margin_top(4);
        list_box.set_margin_bottom(8);

        canvas_box.append(&list_box);
        let (overlay, band) = create_rubberband_overlay(&canvas_box);
        scrolled.set_child(Some(&overlay));
        disable_viewport_scroll_to_focus(&scrolled);
        root.append(&scrolled);

        let view = Rc::new(Self {
            root,
            scrolled,
            canvas_box,
            list_box,
            header_cols: RefCell::new(header_cols),
            preview_cache,
            tags,
            callbacks,
            current_dir: RefCell::new(PathBuf::from("/")),
            sort_options: RefCell::new(SortOptions::default()),
            tree_roots: RefCell::new(Vec::new()),
            visible_items: RefCell::new(Vec::new()),
            expanded_paths: RefCell::new(HashSet::new()),
            rows: RefCell::new(Vec::new()),
            selection: RefCell::new(SelectionState::default()),
            typeahead: RefCell::new(TypeAheadState::default()),
            renaming: Rc::new(Cell::new(false)),
            active_rename_cancel: RefCell::new(None),
            deferred_collapse: Rc::new(RefCell::new(None)),
            rubberband: RefCell::new(None),
            view_id: next_view_id(),
            generation: Cell::new(0),
        });

        view.set_sort_indicator(SortKey::Name, SortOrder::Ascending);
        Self::install_controllers(&view, &overlay, &band);
        {
            let v_emph = Rc::downgrade(&view);
            connect_emphasis_watcher(
                &view.list_box,
                Rc::new(move || {
                    if let Some(v) = v_emph.upgrade() {
                        v.sync_selection_styles();
                    }
                }),
            );
        }
        view
    }

    fn build_header_bar(
        on_sort_requested: &Rc<dyn Fn(SortKey)>,
    ) -> (gtk::Box, Vec<HeaderColWidgets>) {
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        header.add_css_class("finder-list-header");
        header.set_height_request(28);
        header.set_hexpand(true);

        let cols_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cols_box.set_hexpand(true);
        cols_box.set_valign(gtk::Align::Fill);

        let defs = [
            (SortKey::Name, tr("Name"), None, true, gtk::Align::Start),
            (
                SortKey::DateModified,
                tr("Date Modified"),
                Some(152),
                false,
                gtk::Align::Start,
            ),
            (SortKey::Size, tr("Size"), Some(84), false, gtk::Align::End),
            (SortKey::Kind, tr("Kind"), Some(155), false, gtk::Align::Start),
        ];

        let mut cols = Vec::with_capacity(defs.len());
        for (idx, (key, title, width, expand, align)) in defs.into_iter().enumerate() {
            if idx > 0 {
                let divider = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                divider.add_css_class("finder-list-divider");
                divider.set_size_request(1, 14);
                divider.set_valign(gtk::Align::Center);
                cols_box.append(&divider);
            }

            let btn = gtk::Button::new();
            btn.add_css_class("finder-list-header-btn");
            btn.set_has_frame(false);
            btn.set_focusable(false);
            btn.set_hexpand(expand);
            if let Some(w) = width {
                btn.set_width_request(w);
            }

            let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            hbox.set_hexpand(true);
            hbox.set_valign(gtk::Align::Center);

            let lbl = gtk::Label::new(Some(&title));
            lbl.add_css_class("finder-muted");
            lbl.set_ellipsize(pango::EllipsizeMode::End);

            let arrow = make_artwork_picture(9, 9);
            arrow.set_margin_end(4);
            arrow.set_visible(false);

            if align == gtk::Align::End {
                let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                spacer.set_hexpand(true);
                hbox.append(&spacer);
                lbl.set_xalign(1.0);
                hbox.append(&lbl);
                hbox.append(&arrow);
            } else {
                lbl.set_xalign(0.0);
                lbl.set_hexpand(true);
                if idx == 0 {
                    lbl.set_margin_start(40);
                }
                hbox.append(&lbl);
                hbox.append(&arrow);
            }

            btn.set_child(Some(&hbox));

            let cb = Rc::clone(on_sort_requested);
            btn.connect_clicked(move |_| cb(key));

            cols_box.append(&btn);
            cols.push(HeaderColWidgets { key, label: lbl, arrow });
        }

        header.append(&cols_box);
        (header, cols)
    }

    fn install_controllers(view: &Rc<Self>, overlay: &gtk::Overlay, band: &gtk::Box) {
        // Blank canvas click & right-click
        let click = gtk::GestureClick::new();
        click.set_button(0);
        let v_click = Rc::downgrade(view);
        let anchor = view.canvas_box.clone();
        click.connect_pressed(move |gesture, _n, x, y| {
            let Some(v) = v_click.upgrade() else {
                return;
            };
            if v.renaming.get() {
                return;
            }
            if widget_at_point_has_ancestor::<gtk::ListBoxRow>(&v.canvas_box, x, y) {
                return;
            }
            v.list_box.grab_focus();
            let btn = gesture.current_button();
            if btn == 1 {
                let state = gesture.current_event_state();
                if !state.contains(gdk::ModifierType::CONTROL_MASK)
                    && !state.contains(gdk::ModifierType::SHIFT_MASK)
                {
                    let changed = !v.selection.borrow().selected.is_empty();
                    v.selection.borrow_mut().clear();
                    if changed {
                        v.sync_selection_styles();
                        (v.callbacks.on_selection_changed)(Vec::new());
                    }
                }
            } else if btn == 3 {
                let changed = !v.selection.borrow().selected.is_empty();
                v.selection.borrow_mut().clear();
                if changed {
                    v.sync_selection_styles();
                    (v.callbacks.on_selection_changed)(Vec::new());
                }
                (v.callbacks.on_context_menu)(Vec::new(), x, y, anchor.clone().upcast());
            }
        });
        view.canvas_box.add_controller(click);

        // Left-drag marquee / rubber-band multi-selection from blank space
        let v_ign = Rc::downgrade(view);
        let v_act = Rc::downgrade(view);
        let v_get = Rc::downgrade(view);
        let v_upd = Rc::downgrade(view);
        let rb = RubberbandController::install(
            &view.scrolled,
            overlay,
            band,
            &view.canvas_box,
            RubberbandCallbacks {
                should_ignore_press: Rc::new(move |x, y| {
                    let Some(v) = v_ign.upgrade() else {
                        return true;
                    };
                    v.renaming.get()
                        || widget_at_point_has_ancestor::<gtk::ListBoxRow>(&v.canvas_box, x, y)
                }),
                on_activate: Rc::new(move || {
                    if let Some(v) = v_act.upgrade() {
                        v.list_box.grab_focus();
                    }
                }),
                get_selected: Rc::new(move || {
                    v_get
                        .upgrade()
                        .map(|v| v.selected_paths())
                        .unwrap_or_default()
                }),
                on_update: Rc::new(move |rect, init, mode| {
                    if let Some(v) = v_upd.upgrade() {
                        v.select_in_marquee_rect(rect, init, mode);
                    }
                }),
                on_end: Rc::new(|_| {}),
            },
        );
        *view.rubberband.borrow_mut() = Some(rb);

        // Background drop onto current_dir
        let v_dest = Rc::downgrade(view);
        attach_dir_drop_target(
            &view.canvas_box,
            &view.canvas_box,
            Rc::new(move || {
                v_dest
                    .upgrade()
                    .map(|v| v.current_dir.borrow().clone())
                    .unwrap_or_else(|| PathBuf::from("/"))
            }),
            Rc::clone(&view.callbacks.on_drop_files),
        );

        // Keyboard navigation in Capture phase so ListBox defaults don't override tree nav
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        let v_key = Rc::downgrade(view);
        key_ctrl.connect_key_pressed(move |_, key, _, state| {
            let Some(v) = v_key.upgrade() else {
                return glib::Propagation::Proceed;
            };
            v.handle_key_pressed(key, state)
        });
        view.list_box.add_controller(key_ctrl);
    }

    fn handle_key_pressed(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        if self.renaming.get() {
            return glib::Propagation::Proceed;
        }
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = state.contains(gdk::ModifierType::ALT_MASK);
        let shift = state.contains(gdk::ModifierType::SHIFT_MASK);

        if ctrl && matches!(key, gdk::Key::a | gdk::Key::A) {
            self.select_all();
            return glib::Propagation::Stop;
        }

        if !ctrl && !alt {
            match key {
                gdk::Key::Up => {
                    self.step_with_extend(-1, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Down => {
                    self.step_with_extend(1, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Right => {
                    self.handle_right_key();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Left => {
                    self.handle_left_key();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Home => {
                    self.select_index(0, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::End => {
                    let len = self.visible_items.borrow().len();
                    if len > 0 {
                        self.select_index(len - 1, shift);
                    }
                    return glib::Propagation::Stop;
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    if let Some(entry) = self.primary_entry() {
                        if entry.is_dir {
                            (self.callbacks.on_navigate)(entry.path);
                        } else {
                            (self.callbacks.on_open)(entry.path);
                        }
                        return glib::Propagation::Stop;
                    }
                }
                gdk::Key::F2 => {
                    if let Some(entry) = self.primary_entry() {
                        self.begin_rename(&entry.path);
                        return glib::Propagation::Stop;
                    }
                }
                gdk::Key::Escape => {
                    self.cancel_rubberband();
                    self.typeahead.borrow_mut().clear();
                }
                _ => {
                    if let Some(ch) = key.to_unicode() {
                        if !ch.is_control() && ch != ' ' {
                            self.handle_typeahead(ch);
                            return glib::Propagation::Stop;
                        }
                    }
                }
            }
        }

        glib::Propagation::Proceed
    }

    fn handle_right_key(self: &Rc<Self>) {
        let Some(primary) = self.primary_entry() else {
            self.step_with_extend(1, false);
            return;
        };
        if !primary.is_dir {
            return;
        }
        let is_expanded = self
            .visible_items
            .borrow()
            .iter()
            .find(|r| r.entry.path == primary.path)
            .map(|r| r.expanded)
            .unwrap_or(false);
        if !is_expanded {
            self.set_folder_expanded(&primary.path, true);
        } else {
            let idx_opt = self
                .visible_items
                .borrow()
                .iter()
                .position(|r| r.entry.path == primary.path);
            if let Some(idx) = idx_opt {
                let next_is_child = self
                    .visible_items
                    .borrow()
                    .get(idx + 1)
                    .map(|next| next.parent_path.as_deref() == Some(primary.path.as_path()))
                    .unwrap_or(false);
                if next_is_child {
                    self.select_index(idx + 1, false);
                }
            }
        }
    }

    fn handle_left_key(self: &Rc<Self>) {
        let Some(primary) = self.primary_entry() else {
            return;
        };
        let info = self
            .visible_items
            .borrow()
            .iter()
            .find(|r| r.entry.path == primary.path)
            .map(|r| (r.expanded, r.parent_path.clone()));
        let Some((is_expanded, parent_path)) = info else {
            return;
        };
        if primary.is_dir && is_expanded {
            self.set_folder_expanded(&primary.path, false);
        } else if let Some(parent) = parent_path {
            let parent_idx = self
                .visible_items
                .borrow()
                .iter()
                .position(|r| r.entry.path == parent);
            if let Some(idx) = parent_idx {
                self.select_index(idx, false);
            }
        }
    }

    fn handle_typeahead(&self, ch: char) {
        let items = self.visible_items.borrow();
        if items.is_empty() {
            return;
        }
        let names: Vec<&str> = items.iter().map(|r| r.entry.name.as_str()).collect();
        let order: Vec<PathBuf> = items.iter().map(|r| r.entry.path.clone()).collect();
        let cur_idx = self
            .selection
            .borrow()
            .primary_path(&order)
            .and_then(|p| order.iter().position(|x| x == &p));
        let matched = {
            let mut ta = self.typeahead.borrow_mut();
            let q = ta.push_char(ch, Instant::now());
            find_typeahead_match(&names, cur_idx, q)
        };
        drop(items);
        if let Some(idx) = matched {
            self.select_index(idx, false);
        }
    }

    fn visible_paths(&self) -> Vec<PathBuf> {
        self.visible_items
            .borrow()
            .iter()
            .map(|r| r.entry.path.clone())
            .collect()
    }

    fn step_with_extend(&self, delta: i32, extend: bool) -> Option<FileEntry> {
        let order = self.visible_paths();
        let target = step_selection(&mut self.selection.borrow_mut(), &order, delta, extend)?;
        self.sync_selection_styles();
        if let Some(row) = self.rows.borrow().iter().find(|r| r.path == target) {
            ensure_widget_visible_v(&self.scrolled, &row.list_row);
        }
        let paths = self.selected_paths();
        (self.callbacks.on_selection_changed)(paths);
        self.visible_items
            .borrow()
            .iter()
            .find(|r| r.entry.path == target)
            .map(|r| r.entry.clone())
    }

    fn select_index(&self, idx: usize, extend: bool) {
        let order = self.visible_paths();
        let Some(target) = order.get(idx).cloned() else {
            return;
        };
        {
            let mut sel = self.selection.borrow_mut();
            apply_click_selection(&mut sel, &order, &target, false, extend);
        }
        self.sync_selection_styles();
        if let Some(row) = self.rows.borrow().get(idx) {
            ensure_widget_visible_v(&self.scrolled, &row.list_row);
        }
        let paths = self.selected_paths();
        (self.callbacks.on_selection_changed)(paths);
    }

    fn sync_selection_styles(&self) {
        let sel_set: HashSet<PathBuf> = self.selection.borrow().selected.iter().cloned().collect();
        let emph = is_view_emphasized(&self.list_box);
        let dark = glass::read_theme_state().dark;
        let scale = view_scale(&self.root);
        let rows = self.rows.borrow();
        let len = rows.len();

        for (i, row) in rows.iter().enumerate() {
            let is_sel = sel_set.contains(&row.path);
            let join_above = is_sel && i > 0 && sel_set.contains(&rows[i - 1].path);
            let join_below = is_sel && i + 1 < len && sel_set.contains(&rows[i + 1].path);

            apply_row_selection_classes(&row.list_row, is_sel, emph, join_above, join_below);

            if is_sel {
                row.list_row.remove_css_class("finder-list-row-stripe");
            } else if row.row_idx % 2 == 1 {
                row.list_row.add_css_class("finder-list-row-stripe");
            }

            row.label.set_opacity(if is_sel && emph {
                1.0
            } else if row.is_hidden {
                0.62
            } else {
                1.0
            });

            if let Some(ref pic) = row.disclosure_pic {
                let icon = if row.expanded {
                    VectorIcon::ChevronDown
                } else {
                    VectorIcon::ChevronRight
                };
                let color = if is_sel && emph {
                    selected_chevron_color()
                } else {
                    muted_chevron_color(dark)
                };
                let tex = artwork::render_vector_icon_texture(icon, color, 10, scale);
                set_picture_texture(pic, tex, 10, 10);
            }
        }
    }

    pub fn cancel_rubberband(&self) {
        if let Some(ref rb) = *self.rubberband.borrow() {
            rb.cancel();
        }
    }

    pub fn select_in_marquee_rect(
        &self,
        rect: MarqueeRect,
        initial: &[PathBuf],
        mode: MarqueeMode,
    ) -> bool {
        let mut intersecting = HashSet::new();
        for row in self.rows.borrow().iter() {
            if let Some(bounds) = row.list_row.compute_bounds(&self.canvas_box) {
                let item_rect = MarqueeRect {
                    x: bounds.x() as f64,
                    y: bounds.y() as f64,
                    width: bounds.width() as f64,
                    height: bounds.height() as f64,
                };
                if rect.intersects(&item_rect) {
                    intersecting.insert(row.path.clone());
                }
            }
        }
        let order = self.visible_paths();
        let changed = apply_marquee_selection(
            &mut self.selection.borrow_mut(),
            &order,
            initial,
            &intersecting,
            mode,
        );
        if changed {
            self.sync_selection_styles();
            let paths = self.selected_paths();
            (self.callbacks.on_selection_changed)(paths);
        }
        changed
    }

    fn set_folder_expanded(self: &Rc<Self>, target: &Path, expand: bool) {
        self.cancel_rubberband();
        let saved_scroll = self.scrolled.vadjustment().value();
        let sort = self.sort_options.borrow().clone();
        let mut tags = self.tags.borrow_mut();
        let changed = {
            let mut roots = self.tree_roots.borrow_mut();
            set_tree_node_expanded(&mut roots, target, expand, &mut |dir| {
                list_directory(dir, &sort, &mut tags).unwrap_or_default()
            })
        };
        drop(tags);
        if !changed {
            return;
        }
        if expand {
            self.expanded_paths.borrow_mut().insert(target.to_path_buf());
        } else {
            self.expanded_paths.borrow_mut().remove(target);
        }

        let prev_sel = self.selection.borrow().selected.clone();
        self.rebuild_rows_from_tree();

        let order = self.visible_paths();
        let prev_count = prev_sel.len();
        {
            let mut sel = self.selection.borrow_mut();
            sel.retain_visible(&order);
            if !expand && prev_count > 0 && sel.selected.is_empty() {
                // If collapsed children were selected, select the collapsed parent folder.
                apply_click_selection(&mut sel, &order, target, false, false);
            }
        }
        self.sync_selection_styles();
        if !expand && prev_count != self.selection.borrow().selected.len() {
            (self.callbacks.on_selection_changed)(self.selected_paths());
        }
        save_and_restore_scroll_v(&self.scrolled, true, saved_scroll);
    }

    fn restore_expanded_subtrees(&self) {
        let expanded: Vec<PathBuf> = self.expanded_paths.borrow().iter().cloned().collect();
        if expanded.is_empty() {
            return;
        }
        // Sort shallowest paths first so nested expanded paths expand in order.
        let mut ordered = expanded;
        ordered.sort_by_key(|p| p.components().count());

        let sort = self.sort_options.borrow().clone();
        let mut tags = self.tags.borrow_mut();
        let mut roots = self.tree_roots.borrow_mut();
        for path in ordered {
            let _ = set_tree_node_expanded(&mut roots, &path, true, &mut |dir| {
                list_directory(dir, &sort, &mut tags).unwrap_or_default()
            });
        }
    }

    pub fn set_entries(
        self: &Rc<Self>,
        dir: &Path,
        entries: Vec<FileEntry>,
        preserve_scroll: bool,
    ) {
        self.cancel_rubberband();
        if let Some(cancel) = self.active_rename_cancel.borrow_mut().take() {
            cancel();
        }
        self.renaming.set(false);
        self.typeahead.borrow_mut().clear();

        let saved_scroll = self.scrolled.vadjustment().value();
        let same_dir = *self.current_dir.borrow() == dir;
        *self.current_dir.borrow_mut() = dir.to_path_buf();
        if !same_dir {
            self.expanded_paths.borrow_mut().clear();
        }

        let prev_sel = if same_dir || preserve_scroll {
            self.selection.borrow().selected.clone()
        } else {
            Vec::new()
        };

        *self.tree_roots.borrow_mut() = build_tree_roots(entries);
        if same_dir {
            self.restore_expanded_subtrees();
        }
        self.rebuild_rows_from_tree();

        let order = self.visible_paths();
        if !prev_sel.is_empty() {
            self.selection.borrow_mut().set_paths(&order, &prev_sel);
        } else {
            self.selection.borrow_mut().clear();
        }
        self.sync_selection_styles();
        save_and_restore_scroll_v(&self.scrolled, preserve_scroll, saved_scroll);
    }

    fn rebuild_rows_from_tree(self: &Rc<Self>) {
        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);

        while let Some(child) = self.list_box.first_child() {
            self.list_box.remove(&child);
        }
        self.rows.borrow_mut().clear();

        let items = flatten_tree(&self.tree_roots.borrow());
        *self.visible_items.borrow_mut() = items.clone();
        let mut built = Vec::with_capacity(items.len());
        let dark = glass::read_theme_state().dark;
        let scale = view_scale(&self.root);

        for (row_idx, item) in items.into_iter().enumerate() {
            let entry = &item.entry;
            let list_row = gtk::ListBoxRow::new();
            list_row.add_css_class("finder-list-row");
            if row_idx % 2 == 1 {
                list_row.add_css_class("finder-list-row-stripe");
            }
            list_row.set_height_request(25);
            list_row.set_focusable(false);

            let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            hbox.set_valign(gtk::Align::Center);

            // Name column (disclosure + 16x16 artwork icon + filename + tag dots)
            let name_col = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            name_col.set_hexpand(true);
            name_col.set_margin_end(6);
            name_col.set_valign(gtk::Align::Center);
            if item.depth > 0 {
                name_col.set_margin_start((item.depth * 16) as i32);
            }

            // Sleek 10x10 disclosure chevron for folders
            let disclosure_pic = if entry.is_dir {
                let chevron_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                chevron_wrap.set_size_request(16, 20);
                chevron_wrap.set_valign(gtk::Align::Center);
                chevron_wrap.set_halign(gtk::Align::Center);

                let icon = if item.expanded {
                    VectorIcon::ChevronDown
                } else {
                    VectorIcon::ChevronRight
                };
                let pic = make_artwork_picture(10, 10);
                let tex = artwork::render_vector_icon_texture(
                    icon,
                    muted_chevron_color(dark),
                    10,
                    scale,
                );
                set_picture_texture(&pic, tex, 10, 10);
                chevron_wrap.append(&pic);

                let click = gtk::GestureClick::new();
                click.set_button(1);
                let v_exp = Rc::downgrade(self);
                let p_exp = entry.path.clone();
                let target_state = !item.expanded;
                click.connect_pressed(move |g, _, _, _| {
                    g.set_state(gtk::EventSequenceState::Claimed);
                    if let Some(v) = v_exp.upgrade() {
                        *v.deferred_collapse.borrow_mut() = None;
                        v.list_box.grab_focus();
                        v.set_folder_expanded(&p_exp, target_state);
                    }
                });
                chevron_wrap.add_controller(click);
                name_col.append(&chevron_wrap);
                Some(pic)
            } else {
                let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                spacer.set_size_request(16, 20);
                name_col.append(&spacer);
                None
            };

            // Crisp 16x16 artwork / async thumbnail icon
            let icon_pic = make_artwork_picture(16, 16);
            icon_pic.set_margin_start(2);
            icon_pic.set_margin_end(6);
            name_col.append(&icon_pic);

            apply_entry_artwork(
                &self.preview_cache,
                self.view_id,
                next_gen,
                entry,
                &self.tags,
                16,
                32,
                scale,
                &icon_pic,
            );

            let name_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            name_slot.set_hexpand(true);
            name_slot.set_valign(gtk::Align::Center);

            let label = gtk::Label::new(Some(&entry.name));
            label.set_xalign(0.0);
            label.set_ellipsize(pango::EllipsizeMode::Middle);
            label.set_hexpand(true);
            label.set_tooltip_text(Some(&entry.name));
            if entry.is_hidden {
                label.set_opacity(0.62);
            }
            name_slot.append(&label);
            name_col.append(&name_slot);

            let tags_box = gtk::Box::new(gtk::Orientation::Horizontal, 3);
            tags_box.set_margin_start(4);
            tags_box.set_valign(gtk::Align::Center);
            populate_tag_dots(&tags_box, &entry.tags, 3);
            name_col.append(&tags_box);
            hbox.append(&name_col);

            // Date Modified (aligned with header: 8px start + 136px label + 9px end = 153px)
            let mod_lbl = gtk::Label::new(Some(&entry.formatted_modified()));
            mod_lbl.add_css_class("finder-muted");
            mod_lbl.set_xalign(0.0);
            mod_lbl.set_margin_start(8);
            mod_lbl.set_margin_end(9);
            mod_lbl.set_width_request(136);
            mod_lbl.set_max_width_chars(20);
            mod_lbl.set_ellipsize(pango::EllipsizeMode::End);
            hbox.append(&mod_lbl);

            // Size (aligned with header: 76px label + 9px end = 85px, right-aligned)
            let size_lbl = gtk::Label::new(Some(&entry.formatted_size()));
            size_lbl.add_css_class("finder-muted");
            size_lbl.set_xalign(1.0);
            size_lbl.set_margin_end(9);
            size_lbl.set_width_request(76);
            size_lbl.set_max_width_chars(12);
            hbox.append(&size_lbl);

            // Kind (aligned with header: 8px start + 139px label = 147px, +9px gap = 156px)
            let kind_text = if entry.kind_label.is_empty() {
                entry.mime_type.as_str()
            } else {
                entry.kind_label.as_str()
            };
            let kind_lbl = gtk::Label::new(Some(kind_text));
            kind_lbl.add_css_class("finder-muted");
            kind_lbl.set_xalign(0.0);
            kind_lbl.set_margin_start(8);
            kind_lbl.set_width_request(139);
            kind_lbl.set_max_width_chars(20);
            kind_lbl.set_ellipsize(pango::EllipsizeMode::End);
            hbox.append(&kind_lbl);

            list_row.set_child(Some(&hbox));
            self.list_box.append(&list_row);

            self.attach_row_interactions(&list_row, &hbox, entry);

            built.push(ListRowWidgets {
                row_idx,
                path: entry.path.clone(),
                list_row,
                disclosure_pic,
                expanded: item.expanded,
                icon_pic,
                name_slot,
                label,
                tags_box,
                is_hidden: entry.is_hidden,
            });
        }

        *self.rows.borrow_mut() = built;
    }

    fn attach_row_interactions(
        self: &Rc<Self>,
        list_row: &gtk::ListBoxRow,
        row_box: &gtk::Box,
        entry: &FileEntry,
    ) {
        let click = gtk::GestureClick::new();
        click.set_button(0);

        let v_press = Rc::downgrade(self);
        let path_press = entry.path.clone();
        let is_dir_press = entry.is_dir;
        let anchor = row_box.clone();
        click.connect_pressed(move |gesture, n_press, x, y| {
            let Some(v) = v_press.upgrade() else {
                return;
            };
            if v.renaming.get() {
                return;
            }
            v.list_box.grab_focus();

            let btn = gesture.current_button();
            let state = gesture.current_event_state();
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);

            if btn == 1 {
                if n_press == 2 && !ctrl && !shift {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    *v.deferred_collapse.borrow_mut() = None;
                    let order = v.visible_paths();
                    {
                        let mut sel = v.selection.borrow_mut();
                        apply_click_selection(&mut sel, &order, &path_press, false, false);
                    }
                    v.sync_selection_styles();
                    let paths = v.selected_paths();
                    (v.callbacks.on_selection_changed)(paths);
                    if is_dir_press {
                        (v.callbacks.on_navigate)(path_press.clone());
                    } else {
                        (v.callbacks.on_open)(path_press.clone());
                    }
                    return;
                }

                let defer = !ctrl && !shift && {
                    let sel = v.selection.borrow();
                    sel.contains(&path_press) && sel.selected.len() > 1
                };
                if defer {
                    *v.deferred_collapse.borrow_mut() = Some(path_press.clone());
                } else {
                    *v.deferred_collapse.borrow_mut() = None;
                    let order = v.visible_paths();
                    {
                        let mut sel = v.selection.borrow_mut();
                        apply_click_selection(&mut sel, &order, &path_press, ctrl, shift);
                    }
                    v.sync_selection_styles();
                    let paths = v.selected_paths();
                    (v.callbacks.on_selection_changed)(paths);
                }
            } else if btn == 3 {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                *v.deferred_collapse.borrow_mut() = None;
                let order = v.visible_paths();
                let changed = apply_right_click_selection(
                    &mut v.selection.borrow_mut(),
                    &order,
                    Some(&path_press),
                );
                if changed {
                    v.sync_selection_styles();
                    let paths = v.selected_paths();
                    (v.callbacks.on_selection_changed)(paths);
                }
                let paths = v.selected_paths();
                (v.callbacks.on_context_menu)(paths, x, y, anchor.clone().upcast());
            }
        });

        let v_rel = Rc::downgrade(self);
        let path_rel = entry.path.clone();
        click.connect_released(move |_gesture, n_press, _x, _y| {
            let Some(v) = v_rel.upgrade() else {
                return;
            };
            let deferred = v.deferred_collapse.borrow_mut().take();
            if n_press == 1 && deferred.as_deref() == Some(path_rel.as_path()) {
                let order = v.visible_paths();
                {
                    let mut sel = v.selection.borrow_mut();
                    apply_click_selection(&mut sel, &order, &path_rel, false, false);
                }
                v.sync_selection_styles();
                let paths = v.selected_paths();
                (v.callbacks.on_selection_changed)(paths);
            }
        });
        row_box.add_controller(click);

        // DragSource
        let v_drag = Rc::downgrade(self);
        attach_file_drag_source(
            list_row,
            entry.path.clone(),
            Rc::new(move || {
                v_drag
                    .upgrade()
                    .map(|v| v.selected_paths())
                    .unwrap_or_default()
            }),
        );

        // DropTarget on folder rows
        if entry.is_dir {
            let folder_dest = entry.path.clone();
            attach_dir_drop_target(
                list_row,
                list_row,
                Rc::new(move || folder_dest.clone()),
                Rc::clone(&self.callbacks.on_drop_files),
            );
        }
    }

    pub fn set_sort_options(self: &Rc<Self>, sort: SortOptions) {
        self.cancel_rubberband();
        *self.sort_options.borrow_mut() = sort.clone();
        self.set_sort_indicator(sort.key, sort.order);

        let saved_scroll = self.scrolled.vadjustment().value();
        let prev_sel = self.selection.borrow().selected.clone();
        sort_tree_nodes(&mut self.tree_roots.borrow_mut(), &sort);
        self.rebuild_rows_from_tree();

        let order = self.visible_paths();
        self.selection.borrow_mut().set_paths(&order, &prev_sel);
        self.sync_selection_styles();
        save_and_restore_scroll_v(&self.scrolled, true, saved_scroll);
    }

    pub fn set_sort_indicator(&self, key: SortKey, order: SortOrder) {
        let icon = match order {
            SortOrder::Ascending => VectorIcon::ChevronUp,
            SortOrder::Descending => VectorIcon::ChevronDown,
        };
        let dark = glass::read_theme_state().dark;
        let scale = view_scale(&self.root);
        let tex = artwork::render_vector_icon_texture(icon, muted_chevron_color(dark), 9, scale);
        for col in self.header_cols.borrow().iter() {
            if col.key == key {
                set_picture_texture(&col.arrow, tex.clone(), 9, 9);
                col.arrow.set_visible(true);
                col.label.remove_css_class("finder-muted");
            } else {
                col.arrow.set_visible(false);
                col.label.add_css_class("finder-muted");
            }
        }
    }

    pub fn entries(&self) -> Vec<FileEntry> {
        self.tree_roots
            .borrow()
            .iter()
            .map(|r| r.entry.clone())
            .collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let order = self.visible_paths();
        self.selection.borrow().ordered_selected(&order)
    }

    pub fn set_selected_paths(&self, paths: &[PathBuf]) {
        let order = self.visible_paths();
        self.selection.borrow_mut().set_paths(&order, paths);
        self.sync_selection_styles();
        if let Some(primary) = self.selection.borrow().primary_path(&order) {
            if let Some(row) = self.rows.borrow().iter().find(|r| r.path == primary) {
                ensure_widget_visible_v(&self.scrolled, &row.list_row);
            }
        }
    }

    pub fn select_all(&self) {
        let order = self.visible_paths();
        self.selection.borrow_mut().select_all(&order);
        self.sync_selection_styles();
        let paths = self.selected_paths();
        (self.callbacks.on_selection_changed)(paths);
    }

    pub fn step_selection(&self, delta: i32) -> Option<FileEntry> {
        self.step_with_extend(delta, false)
    }

    pub fn primary_entry(&self) -> Option<FileEntry> {
        let order = self.visible_paths();
        let path = self.selection.borrow().primary_path(&order)?;
        self.visible_items
            .borrow()
            .iter()
            .find(|r| r.entry.path == path)
            .map(|r| r.entry.clone())
    }

    pub fn entry_for_path(&self, path: &Path) -> Option<FileEntry> {
        self.visible_items
            .borrow()
            .iter()
            .find(|r| r.entry.path == path)
            .map(|r| r.entry.clone())
            .or_else(|| find_node(&self.tree_roots.borrow(), path).map(|n| n.entry.clone()))
    }

    pub fn begin_rename(self: &Rc<Self>, path: &Path) {
        if let Some(cancel) = self.active_rename_cancel.borrow_mut().take() {
            cancel();
        }
        let Some(entry_data) = self.entry_for_path(path) else {
            return;
        };
        let rows = self.rows.borrow();
        let Some(row) = rows.iter().find(|r| r.path == path) else {
            return;
        };
        ensure_widget_visible_v(&self.scrolled, &row.list_row);

        let v_focus = Rc::downgrade(self);
        let cancel = start_inline_rename(
            &row.name_slot,
            &row.label,
            &entry_data,
            Rc::clone(&self.renaming),
            Rc::clone(&self.callbacks.on_rename),
            Rc::new(move || {
                if let Some(v) = v_focus.upgrade() {
                    v.focus_active();
                }
            }),
        );
        *self.active_rename_cancel.borrow_mut() = Some(cancel);
    }

    fn refresh_artwork(&self) {
        let scale = view_scale(&self.root);
        let gen = self.generation.get();
        let items = self.visible_items.borrow();
        let rows = self.rows.borrow();
        for (item, row) in items.iter().zip(rows.iter()) {
            apply_entry_artwork(
                &self.preview_cache,
                self.view_id,
                gen,
                &item.entry,
                &self.tags,
                16,
                32,
                scale,
                &row.icon_pic,
            );
        }
    }

    pub fn refresh_tags(&self) {
        {
            let mut mgr = self.tags.borrow_mut();
            refresh_tree_tags(&mut self.tree_roots.borrow_mut(), &mut mgr);
            let mut items = self.visible_items.borrow_mut();
            let rows = self.rows.borrow();
            for (item, row) in items.iter_mut().zip(rows.iter()) {
                item.entry.tags = mgr.tags_for(&item.entry.path);
                populate_tag_dots(&row.tags_box, &item.entry.tags, 3);
            }
        }
        self.refresh_artwork();
    }

    pub fn refresh_theme(&self) {
        self.refresh_artwork();
        self.sync_selection_styles();
        let sort = self.sort_options.borrow().clone();
        self.set_sort_indicator(sort.key, sort.order);
    }

    pub fn focus_active(&self) {
        self.list_box.grab_focus();
    }

    pub fn vadjustment(&self) -> gtk::Adjustment {
        self.scrolled.vadjustment()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use finder_model::FileKind;

    fn make_entry(dir: &str, name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(dir).join(name),
            kind: if is_dir {
                FileKind::Directory
            } else {
                FileKind::Regular
            },
            is_dir,
            is_symlink: false,
            is_hidden: false,
            is_executable: false,
            is_writable: true,
            size: if is_dir { 0 } else { 42 },
            modified_secs: 100,
            created_secs: 100,
            accessed_secs: 100,
            mime_type: String::new(),
            kind_label: if is_dir { "Folder" } else { "Plain Text" }.to_string(),
            icon_name: String::new(),
            tags: Vec::new(),
            children_count: None,
            symlink_target: None,
        }
    }

    #[test]
    fn flat_tree_expand_collapse_preserves_depth_and_order() {
        let mut roots = build_tree_roots(vec![
            make_entry("/root", "Docs", true),
            make_entry("/root", "notes.txt", false),
        ]);

        let flat0 = flatten_tree(&roots);
        assert_eq!(flat0.len(), 2);
        assert_eq!(flat0[0].depth, 0);

        let docs_path = PathBuf::from("/root/Docs");
        let expanded = set_tree_node_expanded(&mut roots, &docs_path, true, &mut |dir| {
            assert_eq!(dir, docs_path);
            vec![
                make_entry("/root/Docs", "Sub", true),
                make_entry("/root/Docs", "readme.md", false),
            ]
        });
        assert!(expanded);

        let flat1 = flatten_tree(&roots);
        let names: Vec<(&str, usize)> = flat1
            .iter()
            .map(|r| (r.entry.name.as_str(), r.depth))
            .collect();
        assert_eq!(
            names,
            [("Docs", 0), ("Sub", 1), ("readme.md", 1), ("notes.txt", 0)]
        );
        assert_eq!(
            flat1[1].parent_path.as_deref(),
            Some(Path::new("/root/Docs"))
        );

        let collapsed = set_tree_node_expanded(&mut roots, &docs_path, false, &mut |_| Vec::new());
        assert!(collapsed);
        let flat2 = flatten_tree(&roots);
        assert_eq!(flat2.len(), 2);
    }
}
