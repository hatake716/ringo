use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use finder_model::{sort_entries, FileEntry, SortOptions, TagManager};
use finder_preview::PreviewCache;
use gtk::prelude::*;

use super::common::{
    apply_click_selection, apply_entry_artwork, apply_marquee_selection,
    apply_right_click_selection, attach_dir_drop_target, attach_file_drag_source,
    connect_emphasis_watcher, create_rubberband_overlay, disable_viewport_scroll_to_focus,
    ensure_widget_visible_v, find_typeahead_match, invalidate_view_thumbnails, is_view_emphasized,
    make_artwork_picture, next_view_id, populate_tag_dots, save_and_restore_scroll_v,
    start_inline_rename, step_selection, view_scale, widget_at_point_has_css_class, MarqueeMode,
    MarqueeRect, RubberbandCallbacks, RubberbandController, SelectionState, TypeAheadState,
};
use super::ViewHostCallbacks;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridMove {
    Left,
    Right,
    Up,
    Down,
}

fn char_visual_cols(ch: char) -> usize {
    let cp = ch as u32;
    if (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE1F).contains(&cp)
        || (0xFE30..=0xFE6F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x20000..=0x3FFFF).contains(&cp)
    {
        2
    } else {
        1
    }
}

fn string_visual_cols(s: &str) -> usize {
    s.chars().map(char_visual_cols).sum()
}

fn grid_label_cols(tile_w: i32) -> usize {
    ((tile_w as usize).saturating_sub(14) / 6).clamp(12, 24)
}

fn middle_ellipsize_cols(s: &str, max_cols: usize) -> String {
    if string_visual_cols(s) <= max_cols {
        return s.to_string();
    }
    if max_cols <= 1 {
        return "…".to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let budget = max_cols - 1;
    let head_budget = (budget / 2).max(1);

    let mut head_count = 0;
    let mut head_cols = 0;
    for &ch in &chars {
        let w = char_visual_cols(ch);
        if head_count > 0 && head_cols + w > head_budget {
            break;
        }
        head_cols += w;
        head_count += 1;
        if head_cols >= head_budget {
            break;
        }
    }

    let tail_budget = budget.saturating_sub(head_cols);
    let mut tail_rev = Vec::new();
    let mut tail_cols = 0;
    for &ch in chars[head_count..].iter().rev() {
        let w = char_visual_cols(ch);
        if tail_cols + w > tail_budget {
            break;
        }
        tail_cols += w;
        tail_rev.push(ch);
    }
    tail_rev.reverse();

    let mut out: String = chars[..head_count].iter().collect();
    out.push('…');
    out.extend(tail_rev);
    out
}

/// Format an Icons view tile filename into at most two centered lines without
/// relying on GTK4's left-aligned multi-line Pango wrap+ellipsize fallback.
pub(crate) fn wrap_grid_label(name: &str, max_line_cols: usize) -> String {
    let limit = max_line_cols.max(4);
    if string_visual_cols(name) <= limit {
        return name.to_string();
    }

    let min_delim_col = limit / 2;
    let mut cols = 0usize;
    let mut hard_split = 0usize;
    let mut delim_split = None;

    for (idx, ch) in name.char_indices() {
        let w = char_visual_cols(ch);
        if cols + w > limit {
            break;
        }
        cols += w;
        let end = idx + ch.len_utf8();
        hard_split = end;
        if matches!(ch, ' ' | '-' | '_' | '.') && cols >= min_delim_col {
            delim_split = Some(end);
        }
    }

    let split_idx = delim_split.unwrap_or(hard_split);
    if split_idx == 0 {
        return middle_ellipsize_cols(name, limit);
    }

    let line1 = name[..split_idx].trim_end_matches(' ');
    let line2 = name[split_idx..].trim_start_matches(' ');
    if line2.is_empty() {
        return line1.to_string();
    }
    if string_visual_cols(line2) <= limit {
        format!("{line1}\n{line2}")
    } else {
        let trunc = middle_ellipsize_cols(line2, limit);
        format!("{line1}\n{trunc}")
    }
}

pub fn compute_grid_step_target(
    current_idx: usize,
    count: usize,
    cols: usize,
    dir: GridMove,
) -> usize {
    if count == 0 {
        return 0;
    }
    let idx = current_idx.min(count - 1);
    let cols = cols.max(1);
    match dir {
        GridMove::Left => idx.saturating_sub(1),
        GridMove::Right => (idx + 1).min(count - 1),
        GridMove::Up => {
            if idx >= cols {
                idx - cols
            } else {
                idx
            }
        }
        GridMove::Down => {
            if idx + cols < count {
                idx + cols
            } else if idx / cols < (count - 1) / cols {
                count - 1
            } else {
                idx
            }
        }
    }
}

struct IconTileWidgets {
    path: PathBuf,
    flow_child: gtk::FlowBoxChild,
    tile_box: gtk::Box,
    icon_pic: gtk::Picture,
    name_slot: gtk::Box,
    label: gtk::Label,
    tags_box: gtk::Box,
    is_hidden: bool,
}

pub struct IconsView {
    pub root: gtk::ScrolledWindow,
    canvas_box: gtk::Box,
    flow_box: gtk::FlowBox,
    preview_cache: Rc<PreviewCache>,
    tags: Rc<RefCell<TagManager>>,
    callbacks: ViewHostCallbacks,
    current_dir: RefCell<PathBuf>,
    entries: RefCell<Vec<FileEntry>>,
    tiles: RefCell<Vec<IconTileWidgets>>,
    selection: RefCell<SelectionState>,
    icon_size: Cell<u32>,
    typeahead: RefCell<TypeAheadState>,
    renaming: Rc<Cell<bool>>,
    active_rename_cancel: RefCell<Option<Rc<dyn Fn()>>>,
    deferred_collapse: Rc<RefCell<Option<PathBuf>>>,
    rubberband: RefCell<Option<RubberbandController>>,
    view_id: u64,
    generation: Cell<u64>,
}

impl IconsView {
    pub fn new(
        preview_cache: Rc<PreviewCache>,
        tags: Rc<RefCell<TagManager>>,
        callbacks: ViewHostCallbacks,
    ) -> Rc<Self> {
        let root = gtk::ScrolledWindow::new();
        root.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.add_css_class("finder-view-canvas");

        let canvas_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        canvas_box.set_hexpand(true);
        canvas_box.set_vexpand(true);

        let flow_box = gtk::FlowBox::new();
        flow_box.set_selection_mode(gtk::SelectionMode::None);
        flow_box.set_activate_on_single_click(false);
        flow_box.set_homogeneous(true);
        flow_box.set_row_spacing(6);
        flow_box.set_column_spacing(6);
        flow_box.set_margin_top(10);
        flow_box.set_margin_bottom(14);
        flow_box.set_margin_start(14);
        flow_box.set_margin_end(14);
        flow_box.set_valign(gtk::Align::Start);
        flow_box.set_hexpand(true);
        flow_box.set_focusable(true);

        canvas_box.append(&flow_box);
        let (overlay, band) = create_rubberband_overlay(&canvas_box);
        root.set_child(Some(&overlay));
        disable_viewport_scroll_to_focus(&root);

        let view = Rc::new(Self {
            root,
            canvas_box,
            flow_box,
            preview_cache,
            tags,
            callbacks,
            current_dir: RefCell::new(PathBuf::from("/")),
            entries: RefCell::new(Vec::new()),
            tiles: RefCell::new(Vec::new()),
            selection: RefCell::new(SelectionState::default()),
            icon_size: Cell::new(64),
            typeahead: RefCell::new(TypeAheadState::default()),
            renaming: Rc::new(Cell::new(false)),
            active_rename_cancel: RefCell::new(None),
            deferred_collapse: Rc::new(RefCell::new(None)),
            rubberband: RefCell::new(None),
            view_id: next_view_id(),
            generation: Cell::new(0),
        });

        Self::install_canvas_controllers(&view, &overlay, &band);
        {
            let v_emph = Rc::downgrade(&view);
            connect_emphasis_watcher(
                &view.flow_box,
                Rc::new(move || {
                    if let Some(v) = v_emph.upgrade() {
                        v.sync_selection_styles();
                    }
                }),
            );
        }
        view
    }

    fn install_canvas_controllers(
        view: &Rc<Self>,
        overlay: &gtk::Overlay,
        band: &gtk::Box,
    ) {
        // Blank canvas click & context menu
        let click = gtk::GestureClick::new();
        click.set_button(0);
        let v_click = Rc::downgrade(view);
        let canvas_anchor = view.canvas_box.clone();
        click.connect_pressed(move |gesture, _n, x, y| {
            let Some(v) = v_click.upgrade() else {
                return;
            };
            if v.renaming.get() {
                return;
            }
            if widget_at_point_has_css_class(&v.canvas_box, x, y, "finder-grid-item") {
                return;
            }
            v.flow_box.grab_focus();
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
                (v.callbacks.on_context_menu)(
                    Vec::new(),
                    x,
                    y,
                    canvas_anchor.clone().upcast(),
                );
            }
        });
        view.canvas_box.add_controller(click);

        // Left-drag marquee / rubber-band multi-selection from blank space
        let v_ign = Rc::downgrade(view);
        let v_act = Rc::downgrade(view);
        let v_get = Rc::downgrade(view);
        let v_upd = Rc::downgrade(view);
        let rb = RubberbandController::install(
            &view.root,
            overlay,
            band,
            &view.canvas_box,
            RubberbandCallbacks {
                should_ignore_press: Rc::new(move |x, y| {
                    let Some(v) = v_ign.upgrade() else {
                        return true;
                    };
                    v.renaming.get()
                        || widget_at_point_has_css_class(&v.canvas_box, x, y, "finder-grid-item")
                }),
                on_activate: Rc::new(move || {
                    if let Some(v) = v_act.upgrade() {
                        v.flow_box.grab_focus();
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
        let get_dest = Rc::new(move || {
            v_dest
                .upgrade()
                .map(|v| v.current_dir.borrow().clone())
                .unwrap_or_else(|| PathBuf::from("/"))
        });
        attach_dir_drop_target(
            &view.canvas_box,
            &view.canvas_box,
            get_dest,
            Rc::clone(&view.callbacks.on_drop_files),
        );

        // Keyboard navigation & type-ahead
        let key_ctrl = gtk::EventControllerKey::new();
        let v_key = Rc::downgrade(view);
        key_ctrl.connect_key_pressed(move |_, key, _, state| {
            let Some(v) = v_key.upgrade() else {
                return glib::Propagation::Proceed;
            };
            v.handle_key_pressed(key, state)
        });
        view.flow_box.add_controller(key_ctrl);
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
                gdk::Key::Left => {
                    self.move_grid(GridMove::Left, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Right => {
                    self.move_grid(GridMove::Right, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Up => {
                    self.move_grid(GridMove::Up, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Down => {
                    self.move_grid(GridMove::Down, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::Home => {
                    self.select_index(0, shift);
                    return glib::Propagation::Stop;
                }
                gdk::Key::End => {
                    let len = self.entries.borrow().len();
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

    fn handle_typeahead(&self, ch: char) {
        let entries = self.entries.borrow();
        if entries.is_empty() {
            return;
        }
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        let current_idx = self.current_cursor_index(&entries);
        let matched = {
            let mut ta = self.typeahead.borrow_mut();
            let query = ta.push_char(ch, Instant::now());
            find_typeahead_match(&names, current_idx, query)
        };
        drop(entries);
        if let Some(idx) = matched {
            self.select_index(idx, false);
        }
    }

    fn current_cursor_index(&self, entries: &[FileEntry]) -> Option<usize> {
        let sel = self.selection.borrow();
        sel.cursor
            .as_ref()
            .and_then(|c| entries.iter().position(|e| &e.path == c))
            .or_else(|| {
                sel.selected
                    .first()
                    .and_then(|s| entries.iter().position(|e| &e.path == s))
            })
    }

    fn visible_paths(&self) -> Vec<PathBuf> {
        self.entries
            .borrow()
            .iter()
            .map(|e| e.path.clone())
            .collect()
    }

    fn measured_columns(&self) -> usize {
        let tiles = self.tiles.borrow();
        if tiles.len() <= 1 {
            return 1;
        }
        if let Some(first_bounds) = tiles[0].flow_child.compute_bounds(&self.flow_box) {
            let y0 = first_bounds.y();
            let mut cols = 0usize;
            for tile in tiles.iter() {
                if let Some(b) = tile.flow_child.compute_bounds(&self.flow_box) {
                    if (b.y() - y0).abs() < 4.0 {
                        cols += 1;
                    } else {
                        break;
                    }
                }
            }
            if cols >= 1 {
                return cols;
            }
        }
        let tile_w = (self.icon_size.get().clamp(32, 128) + 42).max(92) as i32 + 6;
        (self.flow_box.width().max(tile_w) / tile_w).max(1) as usize
    }

    fn move_grid(&self, dir: GridMove, extend: bool) {
        let count = self.entries.borrow().len();
        if count == 0 {
            return;
        }
        let current = {
            let entries = self.entries.borrow();
            self.current_cursor_index(&entries)
        };
        let target_idx = match current {
            Some(idx) => {
                let cols = self.measured_columns();
                compute_grid_step_target(idx, count, cols, dir)
            }
            None => match dir {
                GridMove::Left | GridMove::Up => count - 1,
                GridMove::Right | GridMove::Down => 0,
            },
        };
        self.select_index(target_idx, extend);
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
        if let Some(tile) = self.tiles.borrow().get(idx) {
            ensure_widget_visible_v(&self.root, &tile.flow_child);
        }
        let paths = self.selected_paths();
        (self.callbacks.on_selection_changed)(paths);
    }

    fn sync_selection_styles(&self) {
        let sel_set: HashSet<PathBuf> = self.selection.borrow().selected.iter().cloned().collect();
        let emph = is_view_emphasized(&self.flow_box);
        for tile in self.tiles.borrow().iter() {
            let is_sel = sel_set.contains(&tile.path);
            if is_sel {
                if emph {
                    tile.tile_box.add_css_class("selected");
                    tile.tile_box.remove_css_class("selected-unfocused");
                } else {
                    tile.tile_box.remove_css_class("selected");
                    tile.tile_box.add_css_class("selected-unfocused");
                }
            } else {
                tile.tile_box.remove_css_class("selected");
                tile.tile_box.remove_css_class("selected-unfocused");
            }
            tile.label.set_opacity(if is_sel && emph {
                1.0
            } else if tile.is_hidden {
                0.62
            } else {
                1.0
            });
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
        for tile in self.tiles.borrow().iter() {
            if let Some(bounds) = tile.tile_box.compute_bounds(&self.canvas_box) {
                let item_rect = MarqueeRect {
                    x: bounds.x() as f64,
                    y: bounds.y() as f64,
                    width: bounds.width() as f64,
                    height: bounds.height() as f64,
                };
                if rect.intersects(&item_rect) {
                    intersecting.insert(tile.path.clone());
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

        let saved_scroll = self.root.vadjustment().value();
        let same_dir = *self.current_dir.borrow() == dir;
        *self.current_dir.borrow_mut() = dir.to_path_buf();

        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);

        let prev_sel = if same_dir || preserve_scroll {
            self.selection.borrow().selected.clone()
        } else {
            Vec::new()
        };

        *self.entries.borrow_mut() = entries;
        self.rebuild_tiles(next_gen);

        let order = self.visible_paths();
        if !prev_sel.is_empty() {
            self.selection.borrow_mut().set_paths(&order, &prev_sel);
        } else {
            self.selection.borrow_mut().clear();
        }
        self.sync_selection_styles();
        save_and_restore_scroll_v(&self.root, preserve_scroll, saved_scroll);
    }

    fn rebuild_tiles(self: &Rc<Self>, gen: u64) {
        while let Some(child) = self.flow_box.first_child() {
            self.flow_box.remove(&child);
        }
        self.tiles.borrow_mut().clear();

        let icon_px = self.icon_size.get().clamp(32, 128);
        let tile_w = (icon_px + 42).max(92) as i32;
        let max_line_cols = grid_label_cols(tile_w);
        let scale = view_scale(&self.root);
        let thumb_fetch_px = (icon_px * (scale as u32)).max(96);
        let entries = self.entries.borrow().clone();
        let mut built = Vec::with_capacity(entries.len());

        for entry in entries {
            let flow_child = gtk::FlowBoxChild::new();
            flow_child.set_valign(gtk::Align::Start);
            flow_child.set_focusable(false);

            let tile_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
            tile_box.add_css_class("finder-grid-item");
            tile_box.set_size_request(tile_w, -1);
            tile_box.set_halign(gtk::Align::Center);
            tile_box.set_valign(gtk::Align::Start);
            tile_box.set_tooltip_text(Some(&entry.name));

            // Authentic macOS icon wrap (only this box gets the translucent grey highlight)
            let icon_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
            icon_wrap.add_css_class("finder-grid-icon-wrap");
            icon_wrap.set_halign(gtk::Align::Center);
            icon_wrap.set_valign(gtk::Align::Center);

            let icon_pic = make_artwork_picture(icon_px as i32, icon_px as i32);
            icon_wrap.append(&icon_pic);
            tile_box.append(&icon_wrap);

            apply_entry_artwork(
                &self.preview_cache,
                self.view_id,
                gen,
                &entry,
                &self.tags,
                icon_px,
                thumb_fetch_px,
                scale,
                &icon_pic,
            );

            // Label + up to 3 color tag dots + inline rename slot wrapped tightly in .finder-grid-label
            let label_wrap = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            label_wrap.add_css_class("finder-grid-label");
            label_wrap.set_halign(gtk::Align::Center);
            label_wrap.set_valign(gtk::Align::Start);

            let tags_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            tags_box.set_valign(gtk::Align::Center);
            populate_tag_dots(&tags_box, &entry.tags, 3);
            label_wrap.append(&tags_box);

            let name_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            name_slot.set_halign(gtk::Align::Center);

            let formatted = wrap_grid_label(&entry.name, max_line_cols);
            let label = gtk::Label::new(Some(&formatted));
            label.set_halign(gtk::Align::Center);
            label.set_xalign(0.5);
            label.set_justify(gtk::Justification::Center);
            label.set_wrap(false);
            label.set_ellipsize(pango::EllipsizeMode::None);
            if entry.is_hidden {
                label.set_opacity(0.62);
            }
            name_slot.append(&label);
            label_wrap.append(&name_slot);

            tile_box.append(&label_wrap);
            flow_child.set_child(Some(&tile_box));
            self.flow_box.insert(&flow_child, -1);

            self.attach_tile_interactions(&tile_box, &icon_wrap, &entry);

            built.push(IconTileWidgets {
                path: entry.path,
                flow_child,
                tile_box,
                icon_pic,
                name_slot,
                label,
                tags_box,
                is_hidden: entry.is_hidden,
            });
        }

        *self.tiles.borrow_mut() = built;
    }

    fn attach_tile_interactions(
        self: &Rc<Self>,
        tile_box: &gtk::Box,
        icon_wrap: &gtk::Box,
        entry: &FileEntry,
    ) {
        let click = gtk::GestureClick::new();
        click.set_button(0);

        let v_press = Rc::downgrade(self);
        let path_press = entry.path.clone();
        let is_dir_press = entry.is_dir;
        let tile_anchor = tile_box.clone();
        click.connect_pressed(move |gesture, n_press, x, y| {
            let Some(v) = v_press.upgrade() else {
                return;
            };
            if v.renaming.get() {
                return;
            }
            v.flow_box.grab_focus();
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
                (v.callbacks.on_context_menu)(paths, x, y, tile_anchor.clone().upcast());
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
        tile_box.add_controller(click);

        // DragSource
        let v_drag = Rc::downgrade(self);
        attach_file_drag_source(
            tile_box,
            entry.path.clone(),
            Rc::new(move || {
                v_drag
                    .upgrade()
                    .map(|v| v.selected_paths())
                    .unwrap_or_default()
            }),
        );

        // DropTarget on folders
        if entry.is_dir {
            let folder_dest = entry.path.clone();
            attach_dir_drop_target(
                tile_box,
                icon_wrap,
                Rc::new(move || folder_dest.clone()),
                Rc::clone(&self.callbacks.on_drop_files),
            );
        }
    }

    pub fn set_sort_options(self: &Rc<Self>, sort: &SortOptions) {
        self.cancel_rubberband();
        let saved_scroll = self.root.vadjustment().value();
        let prev_sel = self.selection.borrow().selected.clone();
        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);

        {
            let mut entries = self.entries.borrow_mut();
            sort_entries(&mut entries, sort);
        }
        self.rebuild_tiles(next_gen);
        let order = self.visible_paths();
        self.selection.borrow_mut().set_paths(&order, &prev_sel);
        self.sync_selection_styles();
        save_and_restore_scroll_v(&self.root, true, saved_scroll);
    }

    pub fn set_icon_size(&self, px: u32) {
        let clamped = px.clamp(32, 128);
        if self.icon_size.get() == clamped {
            return;
        }
        self.cancel_rubberband();
        self.icon_size.set(clamped);

        let tile_w = (clamped + 42).max(92) as i32;
        let max_line_cols = grid_label_cols(tile_w);
        let scale = view_scale(&self.root);
        let thumb_fetch_px = (clamped * (scale as u32)).max(96);
        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);

        let entries = self.entries.borrow();
        let tiles = self.tiles.borrow();
        for (tile, entry) in tiles.iter().zip(entries.iter()) {
            tile.tile_box.set_size_request(tile_w, -1);
            tile.label
                .set_text(&wrap_grid_label(&entry.name, max_line_cols));
            apply_entry_artwork(
                &self.preview_cache,
                self.view_id,
                next_gen,
                entry,
                &self.tags,
                clamped,
                thumb_fetch_px,
                scale,
                &tile.icon_pic,
            );
        }
    }

    pub fn entries(&self) -> Vec<FileEntry> {
        self.entries.borrow().clone()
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
            if let Some(tile) = self.tiles.borrow().iter().find(|t| t.path == primary) {
                ensure_widget_visible_v(&self.root, &tile.flow_child);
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
        let order = self.visible_paths();
        let target = step_selection(&mut self.selection.borrow_mut(), &order, delta, false)?;
        self.sync_selection_styles();
        if let Some(tile) = self.tiles.borrow().iter().find(|t| t.path == target) {
            ensure_widget_visible_v(&self.root, &tile.flow_child);
        }
        let paths = self.selected_paths();
        (self.callbacks.on_selection_changed)(paths);
        self.entries
            .borrow()
            .iter()
            .find(|e| e.path == target)
            .cloned()
    }

    pub fn primary_entry(&self) -> Option<FileEntry> {
        let order = self.visible_paths();
        let path = self.selection.borrow().primary_path(&order)?;
        self.entries
            .borrow()
            .iter()
            .find(|e| e.path == path)
            .cloned()
    }

    pub fn begin_rename(self: &Rc<Self>, path: &Path) {
        if let Some(cancel) = self.active_rename_cancel.borrow_mut().take() {
            cancel();
        }
        let entry_opt = self
            .entries
            .borrow()
            .iter()
            .find(|e| e.path == path)
            .cloned();
        let Some(entry_data) = entry_opt else {
            return;
        };

        let tiles = self.tiles.borrow();
        let Some(tile) = tiles.iter().find(|t| t.path == path) else {
            return;
        };
        ensure_widget_visible_v(&self.root, &tile.flow_child);

        let v_focus = Rc::downgrade(self);
        let cancel = start_inline_rename(
            &tile.name_slot,
            &tile.label,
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
        let icon_px = self.icon_size.get().clamp(32, 128);
        let scale = view_scale(&self.root);
        let thumb_fetch_px = (icon_px * (scale as u32)).max(96);
        let gen = self.generation.get();
        let entries = self.entries.borrow();
        let tiles = self.tiles.borrow();
        for (entry, tile) in entries.iter().zip(tiles.iter()) {
            apply_entry_artwork(
                &self.preview_cache,
                self.view_id,
                gen,
                entry,
                &self.tags,
                icon_px,
                thumb_fetch_px,
                scale,
                &tile.icon_pic,
            );
        }
    }

    pub fn refresh_tags(&self) {
        {
            let mut mgr = self.tags.borrow_mut();
            let mut entries = self.entries.borrow_mut();
            let tiles = self.tiles.borrow();
            for (entry, tile) in entries.iter_mut().zip(tiles.iter()) {
                entry.tags = mgr.tags_for(&entry.path);
                populate_tag_dots(&tile.tags_box, &entry.tags, 3);
            }
        }
        self.refresh_artwork();
    }

    pub fn refresh_theme(&self) {
        self.refresh_artwork();
    }

    pub fn focus_active(&self) {
        self.flow_box.grab_focus();
    }

    pub fn vadjustment(&self) -> gtk::Adjustment {
        self.root.vadjustment()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_step_target_navigates_rows_and_clamps() {
        // 7 items in 3-column grid:
        // 0 1 2
        // 3 4 5
        // 6
        assert_eq!(compute_grid_step_target(0, 7, 3, GridMove::Left), 0);
        assert_eq!(compute_grid_step_target(0, 7, 3, GridMove::Up), 0);
        assert_eq!(compute_grid_step_target(1, 7, 3, GridMove::Down), 4);
        assert_eq!(compute_grid_step_target(4, 7, 3, GridMove::Down), 6);
        assert_eq!(compute_grid_step_target(6, 7, 3, GridMove::Up), 3);
        assert_eq!(compute_grid_step_target(5, 7, 3, GridMove::Right), 6);
        assert_eq!(compute_grid_step_target(6, 7, 3, GridMove::Right), 6);
    }

    #[test]
    fn wrap_grid_label_preserves_single_line_and_centers_two_line_cjk() {
        assert_eq!(wrap_grid_label("StudioProjects", 15), "StudioProjects");
        assert_eq!(wrap_grid_label("StrataWorkspace", 15), "StrataWorkspace");
        assert_eq!(wrap_grid_label("デスクトップ", 15), "デスクトップ");

        let wrapped_cjk = wrap_grid_label("デフォルトプロジェクト", 15);
        assert_eq!(wrapped_cjk, "デフォルトプロ\nジェクト");

        let wrapped_delim = wrap_grid_label("my-work-space.code-workspace", 15);
        assert_eq!(wrapped_delim, "my-work-space.\ncode-workspace");

        let wrapped_long = wrap_grid_label("VeryLongDirectoryNameExample.tar.gz", 15);
        let mut lines = wrapped_long.lines();
        let l1 = lines.next().unwrap();
        let l2 = lines.next().unwrap();
        assert!(lines.next().is_none());
        assert!(string_visual_cols(l1) <= 15);
        assert!(string_visual_cols(l2) <= 15);
        assert!(l2.contains('…'));
        assert!(l2.ends_with(".gz"));
    }
}
