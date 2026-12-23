use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use finder_model::{list_directory, sort_entries, tr, FileEntry, SortOptions, TagManager};
use finder_preview::PreviewCache;
use gtk::prelude::*;

use crate::artwork::{self, VectorIcon};
use crate::glass;

use super::common::{
    apply_click_selection, apply_entry_artwork, apply_marquee_selection,
    apply_right_click_selection, apply_row_selection_classes, attach_dir_drop_target,
    attach_file_drag_source, connect_emphasis_watcher, create_rubberband_overlay,
    disable_viewport_scroll_to_focus, ensure_widget_visible_h, ensure_widget_visible_v,
    find_typeahead_match, invalidate_view_thumbnails, is_view_emphasized, make_artwork_picture,
    muted_chevron_color, next_view_id, populate_tag_dots, selected_chevron_color,
    set_picture_texture, start_inline_rename, step_selection, view_scale,
    widget_at_point_has_ancestor, MarqueeMode, MarqueeRect, RubberbandCallbacks,
    RubberbandController, SelectionState, TypeAheadState,
};
use super::preview_pane::PreviewInspector;
use super::ViewHostCallbacks;

pub fn prune_slice_after<T>(items: &mut Vec<T>, keep_through: usize) {
    if items.len() > keep_through + 1 {
        items.truncate(keep_through + 1);
    }
}

pub fn miller_next_chain(
    current_dirs: &[PathBuf],
    clicked_col: usize,
    opened_dir: &Path,
) -> Vec<PathBuf> {
    let mut next: Vec<PathBuf> = current_dirs
        .iter()
        .take(clicked_col + 1)
        .cloned()
        .collect();
    next.push(opened_dir.to_path_buf());
    next
}

struct ColumnRowWidgets {
    path: PathBuf,
    list_row: gtk::ListBoxRow,
    icon_pic: gtk::Picture,
    chevron_pic: Option<gtk::Picture>,
    name_slot: gtk::Box,
    label: gtk::Label,
    tags_box: gtk::Box,
    is_hidden: bool,
}

struct ColumnPane {
    dir_path: PathBuf,
    pane_box: gtk::Box,
    scrolled: gtk::ScrolledWindow,
    canvas_box: gtk::Box,
    list_box: gtk::ListBox,
    entries: RefCell<Vec<FileEntry>>,
    rows: RefCell<Vec<ColumnRowWidgets>>,
    selection: RefCell<SelectionState>,
    deferred_collapse: Rc<RefCell<Option<PathBuf>>>,
    rubberband: RefCell<Option<RubberbandController>>,
}

impl ColumnPane {
    fn cancel_rubberband(&self) {
        if let Some(ref rb) = *self.rubberband.borrow() {
            rb.cancel();
        }
    }

    fn visible_paths(&self) -> Vec<PathBuf> {
        self.entries
            .borrow()
            .iter()
            .map(|e| e.path.clone())
            .collect()
    }

    fn sync_selection_styles(
        &self,
        is_active: bool,
        is_ancestor: bool,
        chain_child: Option<&Path>,
        emphasized: bool,
        dark: bool,
        scale: i32,
    ) {
        let sel_set: HashSet<PathBuf> = self.selection.borrow().selected.iter().cloned().collect();
        let rows = self.rows.borrow();
        let len = rows.len();

        for (i, row) in rows.iter().enumerate() {
            if is_active {
                let is_sel = sel_set.contains(&row.path);
                let join_above = is_sel && i > 0 && sel_set.contains(&rows[i - 1].path);
                let join_below = is_sel && i + 1 < len && sel_set.contains(&rows[i + 1].path);
                apply_row_selection_classes(&row.list_row, is_sel, emphasized, join_above, join_below);
                if is_sel && !emphasized {
                    row.list_row.add_css_class("ancestor-selected");
                } else {
                    row.list_row.remove_css_class("ancestor-selected");
                }

                let on_accent = is_sel && emphasized;
                row.label.set_opacity(if on_accent {
                    1.0
                } else if row.is_hidden {
                    0.62
                } else {
                    1.0
                });

                if let Some(ref chev) = row.chevron_pic {
                    let color = if on_accent {
                        selected_chevron_color()
                    } else {
                        muted_chevron_color(dark)
                    };
                    let tex = artwork::render_vector_icon_texture(
                        VectorIcon::ChevronRight,
                        color,
                        10,
                        scale,
                    );
                    set_picture_texture(chev, tex, 10, 10);
                }
            } else {
                let ancestor_hit = is_ancestor
                    && (chain_child.is_some_and(|p| p == row.path)
                        || (chain_child.is_none() && sel_set.contains(&row.path)));
                apply_row_selection_classes(&row.list_row, false, emphasized, false, false);
                if ancestor_hit {
                    row.list_row.add_css_class("ancestor-selected");
                } else {
                    row.list_row.remove_css_class("ancestor-selected");
                }
                row.label.set_opacity(if row.is_hidden { 0.62 } else { 1.0 });

                if let Some(ref chev) = row.chevron_pic {
                    let tex = artwork::render_vector_icon_texture(
                        VectorIcon::ChevronRight,
                        muted_chevron_color(dark),
                        10,
                        scale,
                    );
                    set_picture_texture(chev, tex, 10, 10);
                }
            }
        }
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let order = self.visible_paths();
        self.selection.borrow().ordered_selected(&order)
    }

    fn primary_entry(&self) -> Option<FileEntry> {
        let order = self.visible_paths();
        let path = self.selection.borrow().primary_path(&order)?;
        self.entries
            .borrow()
            .iter()
            .find(|e| e.path == path)
            .cloned()
    }
}

pub struct ColumnsView {
    pub root: gtk::ScrolledWindow,
    columns_chain_box: gtk::Box,
    preview_inspector: Rc<PreviewInspector>,
    preview_cache: Rc<PreviewCache>,
    tags: Rc<RefCell<TagManager>>,
    callbacks: ViewHostCallbacks,
    columns: RefCell<Vec<Rc<ColumnPane>>>,
    active_col: Cell<usize>,
    sort_options: RefCell<SortOptions>,
    preview_always_visible: Cell<bool>,
    typeahead: RefCell<TypeAheadState>,
    renaming: Rc<Cell<bool>>,
    active_rename_cancel: RefCell<Option<Rc<dyn Fn()>>>,
    view_id: u64,
    generation: Cell<u64>,
}

impl ColumnsView {
    pub fn new(
        preview_cache: Rc<PreviewCache>,
        tags: Rc<RefCell<TagManager>>,
        callbacks: ViewHostCallbacks,
        on_tags_changed: Rc<dyn Fn()>,
    ) -> Rc<Self> {
        let root = gtk::ScrolledWindow::new();
        root.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.add_css_class("finder-view-canvas");

        let columns_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        columns_box.set_vexpand(true);
        columns_box.set_hexpand(false);

        let columns_chain_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        columns_chain_box.set_vexpand(true);

        let preview_inspector = PreviewInspector::new(
            Rc::clone(&preview_cache),
            Rc::clone(&tags),
            callbacks.clone(),
            on_tags_changed,
        );
        preview_inspector.root.set_visible(false);

        columns_box.append(&columns_chain_box);
        columns_box.append(&preview_inspector.root);
        root.set_child(Some(&columns_box));
        disable_viewport_scroll_to_focus(&root);

        let view = Rc::new(Self {
            root,
            columns_chain_box,
            preview_inspector,
            preview_cache,
            tags,
            callbacks,
            columns: RefCell::new(Vec::new()),
            active_col: Cell::new(0),
            sort_options: RefCell::new(SortOptions::default()),
            preview_always_visible: Cell::new(false),
            typeahead: RefCell::new(TypeAheadState::default()),
            renaming: Rc::new(Cell::new(false)),
            active_rename_cancel: RefCell::new(None),
            view_id: next_view_id(),
            generation: Cell::new(0),
        });
        {
            let v_emph = Rc::downgrade(&view);
            connect_emphasis_watcher(
                &view.columns_chain_box,
                Rc::new(move || {
                    if let Some(v) = v_emph.upgrade() {
                        v.sync_all_column_selections();
                    }
                }),
            );
        }
        view
    }

    fn sync_all_column_selections(&self) {
        let active = self.active_col.get();
        let emphasized = is_view_emphasized(&self.columns_chain_box);
        let dark = glass::read_theme_state().dark;
        let scale = view_scale(&self.root);
        let cols = self.columns.borrow();
        for (idx, col) in cols.iter().enumerate() {
            let is_active = idx == active;
            let is_ancestor = idx < active;
            let chain_child = if is_ancestor {
                cols.get(idx + 1).map(|next| next.dir_path.as_path())
            } else {
                None
            };
            col.sync_selection_styles(is_active, is_ancestor, chain_child, emphasized, dark, scale);
        }
    }

    fn column_index(&self, col: &Rc<ColumnPane>) -> Option<usize> {
        self.columns
            .borrow()
            .iter()
            .position(|c| Rc::ptr_eq(c, col))
    }

    pub fn set_preview_always_visible(&self, visible: bool) {
        self.preview_always_visible.set(visible);
        self.update_preview_pane();
    }

    pub fn set_entries(
        self: &Rc<Self>,
        dir: &Path,
        entries: Vec<FileEntry>,
        preserve_scroll: bool,
    ) {
        self.cancel_all_rubberbands();
        if let Some(cancel) = self.active_rename_cancel.borrow_mut().take() {
            cancel();
        }
        self.renaming.set(false);
        self.typeahead.borrow_mut().clear();

        let prev_root_matches = self
            .columns
            .borrow()
            .first()
            .map(|c| c.dir_path == dir)
            .unwrap_or(false);

        if prev_root_matches && preserve_scroll {
            self.refresh_existing_chain(dir, entries);
            return;
        }

        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);

        while let Some(child) = self.columns_chain_box.first_child() {
            self.columns_chain_box.remove(&child);
        }
        self.columns.borrow_mut().clear();
        self.active_col.set(0);

        let col0 = self.build_column_pane(dir.to_path_buf(), entries, next_gen);
        self.columns_chain_box.append(&col0.pane_box);
        self.columns.borrow_mut().push(col0);
        self.update_preview_pane();
    }

    fn refresh_existing_chain(self: &Rc<Self>, root_dir: &Path, root_entries: Vec<FileEntry>) {
        self.cancel_all_rubberbands();
        let existing_dirs: Vec<PathBuf> = self
            .columns
            .borrow()
            .iter()
            .map(|c| c.dir_path.clone())
            .collect();
        let existing_sels: Vec<Vec<PathBuf>> = self
            .columns
            .borrow()
            .iter()
            .map(|c| c.selected_paths())
            .collect();
        let existing_scrolls: Vec<f64> = self
            .columns
            .borrow()
            .iter()
            .map(|c| c.scrolled.vadjustment().value())
            .collect();
        let prev_active = self.active_col.get();
        let hadj_val = self.root.hadjustment().value();

        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);

        while let Some(child) = self.columns_chain_box.first_child() {
            self.columns_chain_box.remove(&child);
        }
        self.columns.borrow_mut().clear();

        let sort = self.sort_options.borrow().clone();
        for (idx, col_dir) in existing_dirs.into_iter().enumerate() {
            let col_entries = if idx == 0 {
                root_entries.clone()
            } else {
                if !col_dir.exists() {
                    break;
                }
                let mut mgr = self.tags.borrow_mut();
                match list_directory(&col_dir, &sort, &mut mgr) {
                    Ok(list) => list,
                    Err(_) => break,
                }
            };

            let pane = self.build_column_pane(col_dir, col_entries, next_gen);
            if let Some(sel) = existing_sels.get(idx) {
                let order = pane.visible_paths();
                pane.selection.borrow_mut().set_paths(&order, sel);
            }
            if let Some(&scroll) = existing_scrolls.get(idx) {
                let adj = pane.scrolled.vadjustment();
                glib::idle_add_local_once(move || {
                    let max_val = (adj.upper() - adj.page_size()).max(0.0);
                    adj.set_value(scroll.clamp(0.0, max_val));
                });
            }
            self.columns_chain_box.append(&pane.pane_box);
            self.columns.borrow_mut().push(pane);
        }

        let len = self.columns.borrow().len();
        if len > 0 {
            self.active_col.set(prev_active.min(len - 1));
        } else {
            self.active_col.set(0);
            let col0 = self.build_column_pane(root_dir.to_path_buf(), root_entries, next_gen);
            self.columns_chain_box.append(&col0.pane_box);
            self.columns.borrow_mut().push(col0);
        }

        let hadj = self.root.hadjustment();
        glib::idle_add_local_once(move || {
            let max_val = (hadj.upper() - hadj.page_size()).max(0.0);
            hadj.set_value(hadj_val.clamp(0.0, max_val));
        });
        self.sync_all_column_selections();
        self.update_preview_pane();
    }

    fn build_column_pane(
        self: &Rc<Self>,
        dir_path: PathBuf,
        entries: Vec<FileEntry>,
        gen: u64,
    ) -> Rc<ColumnPane> {
        let pane_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        pane_box.add_css_class("finder-column");
        pane_box.set_width_request(228);
        pane_box.set_hexpand(false);
        pane_box.set_vexpand(true);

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
        list_box.set_margin_bottom(6);

        let mut built_rows = Vec::with_capacity(entries.len());
        if entries.is_empty() {
            let empty_lbl = gtk::Label::new(Some(&tr("(Empty)")));
            empty_lbl.add_css_class("finder-muted");
            empty_lbl.set_margin_top(24);
            empty_lbl.set_halign(gtk::Align::Center);
            canvas_box.append(&empty_lbl);
        }

        let pane = Rc::new(ColumnPane {
            dir_path: dir_path.clone(),
            pane_box: pane_box.clone(),
            scrolled: scrolled.clone(),
            canvas_box: canvas_box.clone(),
            list_box: list_box.clone(),
            entries: RefCell::new(entries.clone()),
            rows: RefCell::new(Vec::new()),
            selection: RefCell::new(SelectionState::default()),
            deferred_collapse: Rc::new(RefCell::new(None)),
            rubberband: RefCell::new(None),
        });

        let dark = glass::read_theme_state().dark;
        let scale = view_scale(&self.root);

        for entry in &entries {
            let list_row = gtk::ListBoxRow::new();
            list_row.add_css_class("finder-column-row");
            list_row.set_height_request(25);
            list_row.set_focusable(false);

            let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            hbox.set_valign(gtk::Align::Center);

            // Crisp 16x16 artwork / async thumbnail icon
            let icon_pic = make_artwork_picture(16, 16);
            hbox.append(&icon_pic);

            apply_entry_artwork(
                &self.preview_cache,
                self.view_id,
                gen,
                entry,
                &self.tags,
                16,
                32,
                scale,
                &icon_pic,
            );

            // Name + inline rename slot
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
            hbox.append(&name_slot);

            let tags_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            tags_box.set_valign(gtk::Align::Center);
            populate_tag_dots(&tags_box, &entry.tags, 3);
            hbox.append(&tags_box);

            let chevron_pic = if entry.is_dir {
                let pic = make_artwork_picture(10, 10);
                let tex = artwork::render_vector_icon_texture(
                    VectorIcon::ChevronRight,
                    muted_chevron_color(dark),
                    10,
                    scale,
                );
                set_picture_texture(&pic, tex, 10, 10);
                hbox.append(&pic);
                Some(pic)
            } else {
                None
            };

            list_row.set_child(Some(&hbox));
            list_box.append(&list_row);

            self.attach_column_row_interactions(&pane, &list_row, &hbox, entry);

            built_rows.push(ColumnRowWidgets {
                path: entry.path.clone(),
                list_row,
                icon_pic,
                chevron_pic,
                name_slot,
                label,
                tags_box,
                is_hidden: entry.is_hidden,
            });
        }
        *pane.rows.borrow_mut() = built_rows;

        canvas_box.append(&list_box);
        let (overlay, band) = create_rubberband_overlay(&canvas_box);
        scrolled.set_child(Some(&overlay));
        disable_viewport_scroll_to_focus(&scrolled);
        pane_box.append(&scrolled);

        self.attach_column_pane_controllers(&pane, &canvas_box, &overlay, &band);
        pane
    }

    fn attach_column_pane_controllers(
        self: &Rc<Self>,
        pane: &Rc<ColumnPane>,
        canvas_box: &gtk::Box,
        overlay: &gtk::Overlay,
        band: &gtk::Box,
    ) {
        // Blank background click & right-click in this column
        let click = gtk::GestureClick::new();
        click.set_button(0);
        let v_click = Rc::downgrade(self);
        let p_click = Rc::downgrade(pane);
        let anchor = canvas_box.clone();
        click.connect_pressed(move |gesture, _n, x, y| {
            let (Some(v), Some(p)) = (v_click.upgrade(), p_click.upgrade()) else {
                return;
            };
            if v.renaming.get() {
                return;
            }
            if widget_at_point_has_ancestor::<gtk::ListBoxRow>(&anchor, x, y) {
                return;
            }
            p.list_box.grab_focus();
            let col_idx = v.column_index(&p).unwrap_or(0);
            v.active_col.set(col_idx);

            let btn = gesture.current_button();
            if btn == 1 {
                let state = gesture.current_event_state();
                if !state.contains(gdk::ModifierType::CONTROL_MASK)
                    && !state.contains(gdk::ModifierType::SHIFT_MASK)
                {
                    p.selection.borrow_mut().clear();
                    v.truncate_columns_after(col_idx);
                    v.sync_all_column_selections();
                    v.update_preview_pane();
                    (v.callbacks.on_selection_changed)(Vec::new());
                }
            } else if btn == 3 {
                p.selection.borrow_mut().clear();
                v.truncate_columns_after(col_idx);
                v.sync_all_column_selections();
                v.update_preview_pane();
                (v.callbacks.on_selection_changed)(Vec::new());
                (v.callbacks.on_context_menu)(Vec::new(), x, y, anchor.clone().upcast());
            }
        });
        canvas_box.add_controller(click);

        // Left-drag marquee / rubber-band multi-selection from blank space in this column
        let v_ign = Rc::downgrade(self);
        let p_ign = Rc::downgrade(pane);
        let v_act = Rc::downgrade(self);
        let p_act = Rc::downgrade(pane);
        let p_get = Rc::downgrade(pane);
        let v_upd = Rc::downgrade(self);
        let p_upd = Rc::downgrade(pane);
        let v_end = Rc::downgrade(self);
        let p_end = Rc::downgrade(pane);
        let rb = RubberbandController::install(
            &pane.scrolled,
            overlay,
            band,
            canvas_box,
            RubberbandCallbacks {
                should_ignore_press: Rc::new(move |x, y| {
                    let (Some(v), Some(p)) = (v_ign.upgrade(), p_ign.upgrade()) else {
                        return true;
                    };
                    v.renaming.get()
                        || widget_at_point_has_ancestor::<gtk::ListBoxRow>(&p.canvas_box, x, y)
                }),
                on_activate: Rc::new(move || {
                    if let (Some(v), Some(p)) = (v_act.upgrade(), p_act.upgrade()) {
                        p.list_box.grab_focus();
                        let col_idx = v.column_index(&p).unwrap_or(0);
                        v.active_col.set(col_idx);
                        v.truncate_columns_after(col_idx);
                    }
                }),
                get_selected: Rc::new(move || {
                    p_get
                        .upgrade()
                        .map(|p| p.selected_paths())
                        .unwrap_or_default()
                }),
                on_update: Rc::new(move |rect, init, mode| {
                    if let (Some(v), Some(p)) = (v_upd.upgrade(), p_upd.upgrade()) {
                        v.select_in_column_marquee(&p, rect, init, mode);
                    }
                }),
                on_end: Rc::new(move |completed| {
                    if !completed {
                        return;
                    }
                    if let (Some(v), Some(p)) = (v_end.upgrade(), p_end.upgrade()) {
                        if let Some(col_idx) = v.column_index(&p) {
                            let sel = p.selected_paths();
                            if sel.len() == 1 && p.primary_entry().is_some_and(|e| e.is_dir) {
                                v.on_column_selection_updated(col_idx);
                            }
                        }
                    }
                }),
            },
        );
        *pane.rubberband.borrow_mut() = Some(rb);

        // Background drop onto this column's directory
        let col_dest = pane.dir_path.clone();
        attach_dir_drop_target(
            canvas_box,
            canvas_box,
            Rc::new(move || col_dest.clone()),
            Rc::clone(&self.callbacks.on_drop_files),
        );

        // Column keyboard navigation in Capture phase
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        let v_key = Rc::downgrade(self);
        let p_key = Rc::downgrade(pane);
        key_ctrl.connect_key_pressed(move |_, key, _, state| {
            let (Some(v), Some(p)) = (v_key.upgrade(), p_key.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            if let Some(col_idx) = v.column_index(&p) {
                v.active_col.set(col_idx);
            }
            v.handle_key_pressed(key, state)
        });
        pane.list_box.add_controller(key_ctrl);
    }

    fn attach_column_row_interactions(
        self: &Rc<Self>,
        pane: &Rc<ColumnPane>,
        list_row: &gtk::ListBoxRow,
        row_box: &gtk::Box,
        entry: &FileEntry,
    ) {
        let click = gtk::GestureClick::new();
        click.set_button(0);

        let v_press = Rc::downgrade(self);
        let p_press = Rc::downgrade(pane);
        let path_press = entry.path.clone();
        let is_dir_press = entry.is_dir;
        let anchor = row_box.clone();
        click.connect_pressed(move |gesture, n_press, x, y| {
            let (Some(v), Some(p)) = (v_press.upgrade(), p_press.upgrade()) else {
                return;
            };
            if v.renaming.get() {
                return;
            }
            p.list_box.grab_focus();
            let col_idx = v.column_index(&p).unwrap_or(0);
            let prev_active = v.active_col.get();
            v.active_col.set(col_idx);

            let btn = gesture.current_button();
            let state = gesture.current_event_state();
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);

            if btn == 1 {
                if n_press == 2 && !ctrl && !shift {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    *p.deferred_collapse.borrow_mut() = None;
                    let order = p.visible_paths();
                    {
                        let mut sel = p.selection.borrow_mut();
                        apply_click_selection(&mut sel, &order, &path_press, false, false);
                    }
                    v.on_column_selection_updated(col_idx);
                    if is_dir_press {
                        (v.callbacks.on_navigate)(path_press.clone());
                    } else {
                        (v.callbacks.on_open)(path_press.clone());
                    }
                    return;
                }

                let defer = !ctrl && !shift && {
                    let sel = p.selection.borrow();
                    sel.contains(&path_press) && sel.selected.len() > 1
                };
                if defer {
                    *p.deferred_collapse.borrow_mut() = Some(path_press.clone());
                } else {
                    *p.deferred_collapse.borrow_mut() = None;
                    let order = p.visible_paths();
                    {
                        let mut sel = p.selection.borrow_mut();
                        apply_click_selection(&mut sel, &order, &path_press, ctrl, shift);
                    }
                    v.on_column_selection_updated(col_idx);
                }
            } else if btn == 3 {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                *p.deferred_collapse.borrow_mut() = None;
                let order = p.visible_paths();
                let changed = apply_right_click_selection(
                    &mut p.selection.borrow_mut(),
                    &order,
                    Some(&path_press),
                );
                if changed || prev_active != col_idx {
                    v.on_column_selection_updated(col_idx);
                }
                let paths = p.selected_paths();
                (v.callbacks.on_context_menu)(paths, x, y, anchor.clone().upcast());
            }
        });

        let v_rel = Rc::downgrade(self);
        let p_rel = Rc::downgrade(pane);
        let path_rel = entry.path.clone();
        click.connect_released(move |_gesture, n_press, _x, _y| {
            let (Some(v), Some(p)) = (v_rel.upgrade(), p_rel.upgrade()) else {
                return;
            };
            let deferred = p.deferred_collapse.borrow_mut().take();
            if n_press == 1 && deferred.as_deref() == Some(path_rel.as_path()) {
                let col_idx = v.column_index(&p).unwrap_or(0);
                v.active_col.set(col_idx);
                let order = p.visible_paths();
                {
                    let mut sel = p.selection.borrow_mut();
                    apply_click_selection(&mut sel, &order, &path_rel, false, false);
                }
                v.on_column_selection_updated(col_idx);
            }
        });
        row_box.add_controller(click);

        // DragSource
        let p_drag = Rc::downgrade(pane);
        attach_file_drag_source(
            list_row,
            entry.path.clone(),
            Rc::new(move || {
                p_drag
                    .upgrade()
                    .map(|p| p.selected_paths())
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

    fn cancel_all_rubberbands(&self) {
        for col in self.columns.borrow().iter() {
            col.cancel_rubberband();
        }
    }

    fn select_in_column_marquee(
        &self,
        pane: &Rc<ColumnPane>,
        rect: MarqueeRect,
        initial: &[PathBuf],
        mode: MarqueeMode,
    ) -> bool {
        let mut intersecting = HashSet::new();
        for row in pane.rows.borrow().iter() {
            if let Some(bounds) = row.list_row.compute_bounds(&pane.canvas_box) {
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
        let order = pane.visible_paths();
        let changed = apply_marquee_selection(
            &mut pane.selection.borrow_mut(),
            &order,
            initial,
            &intersecting,
            mode,
        );
        if changed {
            self.sync_all_column_selections();
            self.update_preview_pane();
            let paths = pane.selected_paths();
            (self.callbacks.on_selection_changed)(paths);
        }
        changed
    }

    pub fn select_in_marquee_rect(
        &self,
        rect: MarqueeRect,
        initial: &[PathBuf],
        mode: MarqueeMode,
    ) -> bool {
        let pane = {
            let cols = self.columns.borrow();
            cols.get(self.active_col.get()).cloned()
        };
        let Some(pane) = pane else {
            return false;
        };
        self.select_in_column_marquee(&pane, rect, initial, mode)
    }

    fn truncate_columns_after(&self, keep_through: usize) {
        let mut cols = self.columns.borrow_mut();
        let old_len = cols.len();
        if old_len <= keep_through + 1 {
            return;
        }
        for removed in cols.drain((keep_through + 1)..) {
            removed.cancel_rubberband();
            self.columns_chain_box.remove(&removed.pane_box);
        }
    }

    fn on_column_selection_updated(self: &Rc<Self>, col_idx: usize) {
        self.truncate_columns_after(col_idx);

        let (selected_paths, single_dir) = {
            let cols = self.columns.borrow();
            let Some(col) = cols.get(col_idx) else {
                return;
            };
            let sel = col.selected_paths();
            let dir_entry = if sel.len() == 1 {
                col.primary_entry().filter(|e| e.is_dir)
            } else {
                None
            };
            (sel, dir_entry)
        };

        if let Some(dir_entry) = single_dir {
            let sort = self.sort_options.borrow().clone();
            let sub_entries = {
                let mut mgr = self.tags.borrow_mut();
                list_directory(&dir_entry.path, &sort, &mut mgr).unwrap_or_default()
            };
            let gen = self.generation.get();
            let sub_pane = self.build_column_pane(dir_entry.path, sub_entries, gen);
            self.columns_chain_box.append(&sub_pane.pane_box);
            self.columns.borrow_mut().push(sub_pane.clone());
            self.sync_all_column_selections();
            self.update_preview_pane();
            self.scroll_to_right_edge();
        } else {
            self.sync_all_column_selections();
            self.update_preview_pane();
            if self.preview_inspector.root.is_visible() {
                self.scroll_to_right_edge();
            }
        }

        (self.callbacks.on_selection_changed)(selected_paths);
    }

    fn scroll_to_right_edge(&self) {
        let hadj = self.root.hadjustment();
        glib::idle_add_local_once(move || {
            let max_val = (hadj.upper() - hadj.page_size()).max(0.0);
            hadj.set_value(max_val);
        });
    }

    fn update_preview_pane(&self) {
        let col_idx = self.active_col.get();
        let selected_entries = {
            let cols = self.columns.borrow();
            if let Some(col) = cols.get(col_idx) {
                let sel_set: HashSet<PathBuf> = col.selected_paths().into_iter().collect();
                col.entries
                    .borrow()
                    .iter()
                    .filter(|e| sel_set.contains(&e.path))
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        };

        let show_for_selection = match selected_entries.len() {
            0 => false,
            1 => !selected_entries[0].is_dir,
            _ => true,
        };
        let visible = show_for_selection || self.preview_always_visible.get();
        self.preview_inspector.root.set_visible(visible);
        if visible {
            self.preview_inspector.update_selection(&selected_entries);
        }
    }

    fn handle_key_pressed(
        self: &Rc<Self>,
        key: gdk::Key,
        state: gdk::ModifierType,
    ) -> glib::Propagation {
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
                    self.step_active_column(-1, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Down => {
                    self.step_active_column(1, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Right => {
                    self.move_column_right();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Left => {
                    self.move_column_left();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Home => {
                    self.select_index_in_active(0, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::End => {
                    let len = self
                        .columns
                        .borrow()
                        .get(self.active_col.get())
                        .map(|c| c.entries.borrow().len())
                        .unwrap_or(0);
                    if len > 0 {
                        self.select_index_in_active(len - 1, shift);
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
                    self.cancel_all_rubberbands();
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

    fn step_active_column(self: &Rc<Self>, delta: i32, extend: bool) -> Option<FileEntry> {
        let col_idx = self.active_col.get();
        let target = {
            let cols = self.columns.borrow();
            let col = cols.get(col_idx)?;
            let order = col.visible_paths();
            let target = step_selection(&mut col.selection.borrow_mut(), &order, delta, extend)?;
            if let Some(row) = col.rows.borrow().iter().find(|r| r.path == target) {
                ensure_widget_visible_v(&col.scrolled, &row.list_row);
            }
            target
        };
        self.on_column_selection_updated(col_idx);
        self.columns
            .borrow()
            .get(col_idx)
            .and_then(|c| c.entries.borrow().iter().find(|e| e.path == target).cloned())
    }

    fn select_index_in_active(self: &Rc<Self>, idx: usize, extend: bool) {
        let col_idx = self.active_col.get();
        let ok = {
            let cols = self.columns.borrow();
            if let Some(col) = cols.get(col_idx) {
                let order = col.visible_paths();
                if let Some(target) = order.get(idx).cloned() {
                    apply_click_selection(&mut col.selection.borrow_mut(), &order, &target, false, extend);
                    if let Some(row) = col.rows.borrow().get(idx) {
                        ensure_widget_visible_v(&col.scrolled, &row.list_row);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if ok {
            self.on_column_selection_updated(col_idx);
        }
    }

    fn move_column_right(self: &Rc<Self>) {
        let col_idx = self.active_col.get();
        let next_idx = col_idx + 1;
        let next_has_entries = self
            .columns
            .borrow()
            .get(next_idx)
            .map(|c| !c.entries.borrow().is_empty())
            .unwrap_or(false);
        if !next_has_entries {
            return;
        }
        self.active_col.set(next_idx);
        if let Some(next_col) = self.columns.borrow().get(next_idx).cloned() {
            next_col.list_box.grab_focus();
            ensure_widget_visible_h(&self.root, &next_col.pane_box);
        }
        self.select_index_in_active(0, false);
    }

    fn move_column_left(self: &Rc<Self>) {
        let col_idx = self.active_col.get();
        if col_idx == 0 {
            return;
        }
        let prev_idx = col_idx - 1;
        if let Some(cur_col) = self.columns.borrow().get(col_idx) {
            cur_col.selection.borrow_mut().clear();
        }
        self.active_col.set(prev_idx);
        self.truncate_columns_after(prev_idx + 1);
        self.sync_all_column_selections();
        let sel = {
            let cols = self.columns.borrow();
            if let Some(prev_col) = cols.get(prev_idx) {
                prev_col.list_box.grab_focus();
                ensure_widget_visible_h(&self.root, &prev_col.pane_box);
                prev_col.selected_paths()
            } else {
                Vec::new()
            }
        };
        self.update_preview_pane();
        (self.callbacks.on_selection_changed)(sel);
    }

    fn handle_typeahead(self: &Rc<Self>, ch: char) {
        let col_idx = self.active_col.get();
        let matched = {
            let cols = self.columns.borrow();
            let Some(col) = cols.get(col_idx) else {
                return;
            };
            let entries = col.entries.borrow();
            if entries.is_empty() {
                return;
            }
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            let order = col.visible_paths();
            let cur_idx = col
                .selection
                .borrow()
                .primary_path(&order)
                .and_then(|p| order.iter().position(|x| x == &p));
            let mut ta = self.typeahead.borrow_mut();
            let q = ta.push_char(ch, Instant::now());
            find_typeahead_match(&names, cur_idx, q)
        };
        if let Some(idx) = matched {
            self.select_index_in_active(idx, false);
        }
    }

    pub fn set_sort_options_only(&self, sort: SortOptions) {
        *self.sort_options.borrow_mut() = sort;
    }

    pub fn set_sort_options(self: &Rc<Self>, sort: SortOptions) {
        self.cancel_all_rubberbands();
        *self.sort_options.borrow_mut() = sort.clone();
        let cols = self.columns.borrow();
        let col_data: Vec<(PathBuf, Vec<FileEntry>, Vec<PathBuf>)> = cols
            .iter()
            .map(|c| {
                let mut entries = c.entries.borrow().clone();
                sort_entries(&mut entries, &sort);
                (c.dir_path.clone(), entries, c.selected_paths())
            })
            .collect();
        drop(cols);

        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);

        while let Some(child) = self.columns_chain_box.first_child() {
            self.columns_chain_box.remove(&child);
        }
        self.columns.borrow_mut().clear();

        for (dir_path, entries, sel) in col_data {
            let pane = self.build_column_pane(dir_path, entries, next_gen);
            let order = pane.visible_paths();
            pane.selection.borrow_mut().set_paths(&order, &sel);
            self.columns_chain_box.append(&pane.pane_box);
            self.columns.borrow_mut().push(pane);
        }
        self.sync_all_column_selections();
        self.update_preview_pane();
    }

    pub fn entries(&self) -> Vec<FileEntry> {
        self.columns
            .borrow()
            .first()
            .map(|c| c.entries.borrow().clone())
            .unwrap_or_default()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.columns
            .borrow()
            .get(self.active_col.get())
            .map(|c| c.selected_paths())
            .unwrap_or_default()
    }

    pub fn active_directory(&self) -> Option<PathBuf> {
        self.columns
            .borrow()
            .get(self.active_col.get())
            .map(|c| c.dir_path.clone())
    }

    pub fn set_selected_paths(self: &Rc<Self>, paths: &[PathBuf]) {
        if paths.is_empty() {
            if let Some(col) = self.columns.borrow().get(self.active_col.get()) {
                col.selection.borrow_mut().clear();
            }
            self.sync_all_column_selections();
            self.update_preview_pane();
            return;
        }

        let target_col = {
            let cols = self.columns.borrow();
            let active = self.active_col.get();
            if cols
                .get(active)
                .map(|c| c.entries.borrow().iter().any(|e| paths.contains(&e.path)))
                .unwrap_or(false)
            {
                Some(active)
            } else {
                cols.iter()
                    .rposition(|c| c.entries.borrow().iter().any(|e| paths.contains(&e.path)))
            }
        };

        let Some(col_idx) = target_col else {
            return;
        };
        self.active_col.set(col_idx);
        let single_dir = {
            let cols = self.columns.borrow();
            if let Some(col) = cols.get(col_idx) {
                let order = col.visible_paths();
                col.selection.borrow_mut().set_paths(&order, paths);
                if let Some(primary) = col.selection.borrow().primary_path(&order) {
                    if let Some(row) = col.rows.borrow().iter().find(|r| r.path == primary) {
                        ensure_widget_visible_v(&col.scrolled, &row.list_row);
                    }
                }
                let sel = col.selected_paths();
                if sel.len() == 1 {
                    col.primary_entry().filter(|e| e.is_dir)
                } else {
                    None
                }
            } else {
                None
            }
        };
        self.truncate_columns_after(col_idx);
        if let Some(dir_entry) = single_dir {
            let sort = self.sort_options.borrow().clone();
            let sub_entries = {
                let mut mgr = self.tags.borrow_mut();
                list_directory(&dir_entry.path, &sort, &mut mgr).unwrap_or_default()
            };
            let sub_pane =
                self.build_column_pane(dir_entry.path, sub_entries, self.generation.get());
            self.columns_chain_box.append(&sub_pane.pane_box);
            self.columns.borrow_mut().push(sub_pane);
        }
        self.sync_all_column_selections();
        self.update_preview_pane();
    }

    pub fn select_all(&self) {
        let col_idx = self.active_col.get();
        let paths = {
            let cols = self.columns.borrow();
            let Some(col) = cols.get(col_idx) else {
                return;
            };
            let order = col.visible_paths();
            col.selection.borrow_mut().select_all(&order);
            col.selected_paths()
        };
        self.sync_all_column_selections();
        self.update_preview_pane();
        (self.callbacks.on_selection_changed)(paths);
    }

    pub fn step_selection(self: &Rc<Self>, delta: i32) -> Option<FileEntry> {
        self.step_active_column(delta, false)
    }

    pub fn primary_entry(&self) -> Option<FileEntry> {
        self.columns
            .borrow()
            .get(self.active_col.get())
            .and_then(|c| c.primary_entry())
    }

    pub fn begin_rename(self: &Rc<Self>, path: &Path) {
        if let Some(cancel) = self.active_rename_cancel.borrow_mut().take() {
            cancel();
        }
        let cols = self.columns.borrow();
        let active_idx = self.active_col.get();
        let found = cols
            .get(active_idx)
            .and_then(|c| {
                let entry = c.entries.borrow().iter().find(|e| e.path == path).cloned()?;
                Some((Rc::clone(c), entry))
            })
            .or_else(|| {
                cols.iter().rev().find_map(|c| {
                    let entry = c.entries.borrow().iter().find(|e| e.path == path).cloned()?;
                    Some((Rc::clone(c), entry))
                })
            });

        let Some((col, entry_data)) = found else {
            return;
        };
        let rows = col.rows.borrow();
        let Some(row) = rows.iter().find(|r| r.path == path) else {
            return;
        };
        ensure_widget_visible_v(&col.scrolled, &row.list_row);

        let col_weak = Rc::downgrade(&col);
        let cancel = start_inline_rename(
            &row.name_slot,
            &row.label,
            &entry_data,
            Rc::clone(&self.renaming),
            Rc::clone(&self.callbacks.on_rename),
            Rc::new(move || {
                if let Some(c) = col_weak.upgrade() {
                    c.list_box.grab_focus();
                }
            }),
        );
        *self.active_rename_cancel.borrow_mut() = Some(cancel);
    }

    fn refresh_artwork(&self) {
        let scale = view_scale(&self.root);
        let gen = self.generation.get();
        for col in self.columns.borrow().iter() {
            let entries = col.entries.borrow();
            let rows = col.rows.borrow();
            for (entry, row) in entries.iter().zip(rows.iter()) {
                apply_entry_artwork(
                    &self.preview_cache,
                    self.view_id,
                    gen,
                    entry,
                    &self.tags,
                    16,
                    32,
                    scale,
                    &row.icon_pic,
                );
            }
        }
    }

    pub fn refresh_tags(&self) {
        {
            let mut mgr = self.tags.borrow_mut();
            for col in self.columns.borrow().iter() {
                let mut entries = col.entries.borrow_mut();
                let rows = col.rows.borrow();
                for (entry, row) in entries.iter_mut().zip(rows.iter()) {
                    entry.tags = mgr.tags_for(&entry.path);
                    populate_tag_dots(&row.tags_box, &entry.tags, 3);
                }
            }
        }
        self.refresh_artwork();
        self.preview_inspector.refresh_tags();
    }

    pub fn refresh_theme(&self) {
        self.refresh_artwork();
        self.sync_all_column_selections();
        self.preview_inspector.refresh_theme();
    }

    pub fn focus_active(&self) {
        let cols = self.columns.borrow();
        if let Some(col) = cols.get(self.active_col.get()).or_else(|| cols.first()) {
            col.list_box.grab_focus();
        }
    }

    pub fn active_vadjustment(&self) -> Option<gtk::Adjustment> {
        let cols = self.columns.borrow();
        let idx = self.active_col.get().min(cols.len().saturating_sub(1));
        cols.get(idx).map(|c| c.scrolled.vadjustment())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miller_column_pruning_truncates_subcolumns() {
        let mut chain = vec![
            PathBuf::from("/"),
            PathBuf::from("/home"),
            PathBuf::from("/home/takeshi"),
            PathBuf::from("/home/takeshi/Docs"),
        ];
        prune_slice_after(&mut chain, 1);
        assert_eq!(chain, vec![PathBuf::from("/"), PathBuf::from("/home")]);

        let next = miller_next_chain(&chain, 0, Path::new("/etc"));
        assert_eq!(next, vec![PathBuf::from("/"), PathBuf::from("/etc")]);
    }
}
