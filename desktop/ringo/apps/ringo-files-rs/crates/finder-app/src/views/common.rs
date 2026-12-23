use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use finder_model::{FileEntry, TagManager};
use finder_preview::{classify_preview, PreviewCache, PreviewCategory, PreviewError, ThumbnailData};
use gdk::prelude::*;
use gtk::prelude::*;

use crate::artwork::{self, RgbaColor};
use crate::glass;

static NEXT_VIEW_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_THUMB_SLOT: AtomicU64 = AtomicU64::new(1);

pub fn next_view_id() -> u64 {
    NEXT_VIEW_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Default)]
pub struct SelectionState {
    pub selected: Vec<PathBuf>,
    pub anchor: Option<PathBuf>,
    pub cursor: Option<PathBuf>,
}

impl SelectionState {
    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.cursor = None;
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.selected.iter().any(|p| p == path)
    }

    pub fn retain_visible(&mut self, visible_order: &[PathBuf]) {
        let visible_set: HashSet<&PathBuf> = visible_order.iter().collect();
        self.selected.retain(|p| visible_set.contains(p));
        if let Some(ref anchor) = self.anchor {
            if !visible_set.contains(anchor) {
                self.anchor = self.selected.first().cloned();
            }
        }
        if let Some(ref cursor) = self.cursor {
            if !visible_set.contains(cursor) {
                self.cursor = self.selected.first().cloned();
            }
        }
    }

    pub fn set_paths(&mut self, visible_order: &[PathBuf], paths: &[PathBuf]) {
        let wanted: HashSet<&PathBuf> = paths.iter().collect();
        self.selected = visible_order
            .iter()
            .filter(|p| wanted.contains(*p))
            .cloned()
            .collect();
        self.anchor = self.selected.first().cloned();
        self.cursor = self.selected.first().cloned();
    }

    pub fn select_all(&mut self, visible_order: &[PathBuf]) {
        self.selected = visible_order.to_vec();
        if self.anchor.is_none() {
            self.anchor = self.selected.first().cloned();
        }
        if self.cursor.is_none() {
            self.cursor = self.selected.first().cloned();
        }
    }

    pub fn ordered_selected(&self, visible_order: &[PathBuf]) -> Vec<PathBuf> {
        let sel_set: HashSet<&PathBuf> = self.selected.iter().collect();
        visible_order
            .iter()
            .filter(|p| sel_set.contains(*p))
            .cloned()
            .collect()
    }

    pub fn primary_path(&self, visible_order: &[PathBuf]) -> Option<PathBuf> {
        if let Some(ref cursor) = self.cursor {
            if self.contains(cursor) && visible_order.iter().any(|p| p == cursor) {
                return Some(cursor.clone());
            }
        }
        if let Some(ref anchor) = self.anchor {
            if self.contains(anchor) && visible_order.iter().any(|p| p == anchor) {
                return Some(anchor.clone());
            }
        }
        let sel_set: HashSet<&PathBuf> = self.selected.iter().collect();
        visible_order
            .iter()
            .find(|p| sel_set.contains(*p))
            .cloned()
            .or_else(|| self.selected.first().cloned())
    }
}

pub fn apply_click_selection(
    state: &mut SelectionState,
    visible_order: &[PathBuf],
    clicked: &Path,
    ctrl: bool,
    shift: bool,
) {
    let Some(clicked_idx) = visible_order.iter().position(|p| p == clicked) else {
        return;
    };

    if shift {
        let anchor_idx = state
            .anchor
            .as_ref()
            .and_then(|a| visible_order.iter().position(|p| p == a))
            .or_else(|| {
                state
                    .cursor
                    .as_ref()
                    .and_then(|c| visible_order.iter().position(|p| p == c))
            })
            .unwrap_or(clicked_idx);

        let (lo, hi) = if anchor_idx <= clicked_idx {
            (anchor_idx, clicked_idx)
        } else {
            (clicked_idx, anchor_idx)
        };
        let range = &visible_order[lo..=hi];

        if ctrl {
            let mut existing: HashSet<PathBuf> = state.selected.iter().cloned().collect();
            for p in range {
                existing.insert(p.clone());
            }
            state.selected = visible_order
                .iter()
                .filter(|p| existing.contains(*p))
                .cloned()
                .collect();
        } else {
            state.selected = range.to_vec();
        }
        if state.anchor.is_none() {
            state.anchor = Some(visible_order[anchor_idx].clone());
        }
        state.cursor = Some(clicked.to_path_buf());
    } else if ctrl {
        if let Some(pos) = state.selected.iter().position(|p| p == clicked) {
            state.selected.remove(pos);
        } else {
            state.selected.push(clicked.to_path_buf());
            let sel_set: HashSet<PathBuf> = state.selected.iter().cloned().collect();
            state.selected = visible_order
                .iter()
                .filter(|p| sel_set.contains(*p))
                .cloned()
                .collect();
        }
        state.anchor = Some(clicked.to_path_buf());
        state.cursor = Some(clicked.to_path_buf());
    } else {
        state.selected = vec![clicked.to_path_buf()];
        state.anchor = Some(clicked.to_path_buf());
        state.cursor = Some(clicked.to_path_buf());
    }
}

/// Applies macOS Finder right-click semantics: right-clicking an already-selected item
/// preserves the existing multi-selection; right-clicking an unselected item selects only it;
/// right-clicking blank space clears selection. Returns `true` if selection changed.
pub fn apply_right_click_selection(
    state: &mut SelectionState,
    visible_order: &[PathBuf],
    target: Option<&Path>,
) -> bool {
    match target {
        Some(path) => {
            if state.contains(path) {
                state.cursor = Some(path.to_path_buf());
                false
            } else {
                let prev = state.selected.clone();
                if visible_order.iter().any(|p| p == path) {
                    state.selected = vec![path.to_path_buf()];
                    state.anchor = Some(path.to_path_buf());
                    state.cursor = Some(path.to_path_buf());
                } else {
                    state.clear();
                }
                prev != state.selected
            }
        }
        None => {
            if state.selected.is_empty() {
                false
            } else {
                state.clear();
                true
            }
        }
    }
}

pub fn step_selection(
    state: &mut SelectionState,
    visible_order: &[PathBuf],
    delta: i32,
    extend: bool,
) -> Option<PathBuf> {
    if visible_order.is_empty() {
        return None;
    }

    let current_idx = state
        .cursor
        .as_ref()
        .and_then(|c| visible_order.iter().position(|p| p == c))
        .or_else(|| {
            let sel_set: HashSet<&PathBuf> = state.selected.iter().collect();
            visible_order.iter().position(|p| sel_set.contains(p))
        });

    let target_idx = match current_idx {
        Some(cur) => {
            let max_idx = (visible_order.len() - 1) as isize;
            (cur as isize + delta as isize).clamp(0, max_idx) as usize
        }
        None => {
            if delta < 0 {
                visible_order.len() - 1
            } else {
                0
            }
        }
    };

    let target = visible_order[target_idx].clone();
    if extend {
        apply_click_selection(state, visible_order, &target, false, true);
    } else {
        state.selected = vec![target.clone()];
        state.anchor = Some(target.clone());
        state.cursor = Some(target.clone());
    }
    Some(target)
}

/// Returns the character count of the filename stem to pre-select during inline rename.
/// Directories and single-dot dotfiles (like `.bashrc`) select the full name.
pub fn rename_stem_char_len(name: &str, is_dir: bool) -> i32 {
    if is_dir || name == "." || name == ".." {
        return name.chars().count() as i32;
    }
    if name.starts_with('.') && !name[1..].contains('.') {
        return name.chars().count() as i32;
    }
    match Path::new(name).file_stem().and_then(|s| s.to_str()) {
        Some(stem) if !stem.is_empty() => stem.chars().count() as i32,
        _ => name.chars().count() as i32,
    }
}

pub fn validate_inline_rename(raw: &str, original: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\0')
        || trimmed == original
    {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Debug, Clone, Default)]
pub struct TypeAheadState {
    buffer: String,
    last_key: Option<Instant>,
}

impl TypeAheadState {
    const TIMEOUT: Duration = Duration::from_millis(850);

    pub fn push_char(&mut self, ch: char, now: Instant) -> &str {
        let expired = self
            .last_key
            .map(|t| now.saturating_duration_since(t) > Self::TIMEOUT)
            .unwrap_or(true);
        if expired {
            self.buffer.clear();
        }
        self.last_key = Some(now);
        self.buffer.push(ch);
        &self.buffer
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.last_key = None;
    }
}

pub fn find_typeahead_match(
    names: &[&str],
    current_idx: Option<usize>,
    query: &str,
) -> Option<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || names.is_empty() {
        return None;
    }

    if let Some(idx) = names
        .iter()
        .position(|name| name.to_lowercase().starts_with(&q))
    {
        return Some(idx);
    }

    // Repeated same character cycles through entries matching that single character.
    let mut chars = q.chars();
    if let Some(first) = chars.next() {
        if q.chars().count() > 1 && chars.all(|c| c == first) {
            let prefix = first.to_string();
            let start = current_idx.map(|i| (i + 1) % names.len()).unwrap_or(0);
            for offset in 0..names.len() {
                let idx = (start + offset) % names.len();
                if names[idx].to_lowercase().starts_with(&prefix) {
                    return Some(idx);
                }
            }
        }
    }

    None
}

pub fn is_virtual_location(path: &Path) -> bool {
    path.to_str()
        .map(|s| s == "recents:" || s.starts_with("tag:"))
        .unwrap_or(false)
}

pub fn should_accept_drop(sources: &[PathBuf], dest: &Path, is_copy: bool) -> bool {
    if sources.is_empty() || is_virtual_location(dest) {
        return false;
    }
    for src in sources {
        if src == dest || dest.starts_with(src) {
            return false;
        }
    }
    if !is_copy && sources.iter().all(|s| s.parent() == Some(dest)) {
        return false;
    }
    true
}

// --- HiDPI Artwork Paintable & Async Thumbnail Registry ---

mod paintable_imp {
    use std::cell::{Cell, RefCell};

    use gdk::prelude::*;
    use gdk::subclass::prelude::*;

    #[derive(Default)]
    pub struct LogicalPaintable {
        pub texture: RefCell<Option<gdk::Texture>>,
        pub width: Cell<i32>,
        pub height: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LogicalPaintable {
        const NAME: &'static str = "FinderLogicalPaintable";
        type Type = super::LogicalPaintable;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for LogicalPaintable {}

    impl PaintableImpl for LogicalPaintable {
        fn flags(&self) -> gdk::PaintableFlags {
            gdk::PaintableFlags::empty()
        }

        fn intrinsic_width(&self) -> i32 {
            self.width.get().max(1)
        }

        fn intrinsic_height(&self) -> i32 {
            self.height.get().max(1)
        }

        fn intrinsic_aspect_ratio(&self) -> f64 {
            let h = self.height.get();
            if h > 0 {
                self.width.get().max(1) as f64 / h as f64
            } else {
                0.0
            }
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            if let Some(ref tex) = *self.texture.borrow() {
                tex.snapshot(snapshot, width, height);
            }
        }
    }
}

glib::wrapper! {
    pub struct LogicalPaintable(ObjectSubclass<paintable_imp::LogicalPaintable>)
        @implements gdk::Paintable;
}

impl LogicalPaintable {
    pub fn new(texture: gdk::Texture, logical_w: i32, logical_h: i32) -> Self {
        use gdk::subclass::prelude::ObjectSubclassIsExt;
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.width.set(logical_w.max(1));
        imp.height.set(logical_h.max(1));
        *imp.texture.borrow_mut() = Some(texture);
        obj
    }

    pub fn set_texture(&self, texture: gdk::Texture, logical_w: i32, logical_h: i32) {
        use gdk::subclass::prelude::ObjectSubclassIsExt;
        let imp = self.imp();
        let w = logical_w.max(1);
        let h = logical_h.max(1);
        let old_w = imp.width.replace(w);
        let old_h = imp.height.replace(h);
        let size_changed = old_w != w || old_h != h;
        *imp.texture.borrow_mut() = Some(texture);
        if size_changed {
            self.invalidate_size();
        }
        self.invalidate_contents();
    }
}

pub fn make_artwork_picture(logical_w: i32, logical_h: i32) -> gtk::Picture {
    let pic = gtk::Picture::new();
    pic.set_content_fit(gtk::ContentFit::Contain);
    pic.set_can_shrink(true);
    pic.set_size_request(logical_w, logical_h);
    pic.set_halign(gtk::Align::Center);
    pic.set_valign(gtk::Align::Center);
    pic
}

pub fn set_picture_texture(
    pic: &gtk::Picture,
    texture: gdk::Texture,
    logical_w: i32,
    logical_h: i32,
) {
    pic.set_size_request(logical_w, logical_h);
    if let Some(existing) = pic.paintable().and_downcast::<LogicalPaintable>() {
        existing.set_texture(texture, logical_w, logical_h);
    } else {
        let paintable = LogicalPaintable::new(texture, logical_w, logical_h);
        pic.set_paintable(Some(&paintable));
    }
}

pub fn view_scale(widget: &impl IsA<gtk::Widget>) -> i32 {
    widget.scale_factor().max(2)
}

pub fn primary_tag_hex(entry: &FileEntry, tags: &TagManager) -> Option<&'static str> {
    entry.tags.first().map(|tag| tags.color_for_tag(tag))
}

pub fn muted_chevron_color(dark: bool) -> RgbaColor {
    if dark {
        RgbaColor::rgba(255, 255, 255, 145)
    } else {
        RgbaColor::rgba(60, 60, 67, 165)
    }
}

pub fn selected_chevron_color() -> RgbaColor {
    RgbaColor::hex(0xFFFFFF)
}

pub fn render_entry_texture(
    entry: &FileEntry,
    thumb_png: Option<&[u8]>,
    tag_hex: Option<&str>,
    size_px: u32,
    dark: bool,
    scale: i32,
) -> gdk::Texture {
    if entry.is_dir {
        artwork::render_folder_icon(
            &entry.path,
            tag_hex,
            entry.is_symlink,
            entry.is_hidden,
            size_px,
            dark,
            scale,
        )
    } else {
        artwork::render_file_icon(
            entry,
            thumb_png,
            tag_hex,
            entry.is_hidden,
            size_px,
            dark,
            scale,
        )
    }
}

struct PendingThumb {
    view_id: u64,
    generation: u64,
    entry: FileEntry,
    tag_hex: Option<&'static str>,
    tags: Weak<RefCell<TagManager>>,
    size_px: u32,
    scale: i32,
    pic: glib::WeakRef<gtk::Picture>,
}

thread_local! {
    static PENDING_THUMBS: RefCell<HashMap<u64, PendingThumb>> = RefCell::new(HashMap::new());
}

pub fn invalidate_view_thumbnails(view_id: u64, new_gen: u64) {
    PENDING_THUMBS.with(|cell| {
        cell.borrow_mut()
            .retain(|_, p| p.view_id != view_id || p.generation >= new_gen);
    });
}

fn deliver_thumbnail(
    slot_id: u64,
    view_id: u64,
    generation: u64,
    result: Result<ThumbnailData, PreviewError>,
) {
    let target = PENDING_THUMBS.with(|cell| {
        let mut map = cell.borrow_mut();
        let matches = map
            .get(&slot_id)
            .map(|p| p.view_id == view_id && p.generation == generation)
            .unwrap_or(false);
        if matches {
            map.remove(&slot_id)
        } else {
            None
        }
    });

    let Some(target) = target else {
        return;
    };
    let Ok(data) = result else {
        return;
    };
    let Some(pic) = target.pic.upgrade() else {
        return;
    };
    let dark = glass::read_theme_state().dark;
    let live_tag_hex = target
        .tags
        .upgrade()
        .and_then(|mgr_rc| {
            mgr_rc.try_borrow_mut().ok().and_then(|mut mgr| {
                let tags = mgr.tags_for(&target.entry.path);
                tags.first().map(|t| mgr.color_for_tag(t))
            })
        })
        .or(target.tag_hex);

    let tex = render_entry_texture(
        &target.entry,
        Some(&data.png_bytes),
        live_tag_hex,
        target.size_px,
        dark,
        target.scale,
    );
    let logical = target.size_px as i32;
    set_picture_texture(&pic, tex, logical, logical);
}

pub fn entry_supports_thumbnail(entry: &FileEntry) -> bool {
    matches!(
        classify_preview(&entry.path, &entry.mime_type, entry.is_dir),
        PreviewCategory::Image
            | PreviewCategory::Svg
            | PreviewCategory::AnimatedImage
            | PreviewCategory::Pdf
            | PreviewCategory::Video
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_entry_artwork(
    cache: &PreviewCache,
    view_id: u64,
    generation: u64,
    entry: &FileEntry,
    tags_rc: &Rc<RefCell<TagManager>>,
    size_px: u32,
    thumb_fetch_px: u32,
    scale: i32,
    pic: &gtk::Picture,
) {
    let dark = glass::read_theme_state().dark;
    let tag_hex = tags_rc
        .try_borrow()
        .ok()
        .and_then(|mgr| primary_tag_hex(entry, &mgr));
    let logical = size_px as i32;

    if !entry_supports_thumbnail(entry) {
        let tex = render_entry_texture(entry, None, tag_hex, size_px, dark, scale);
        set_picture_texture(pic, tex, logical, logical);
        return;
    }

    if let Some(cached) = cache.get_cached(&entry.path, entry.modified_secs, thumb_fetch_px) {
        let tex = render_entry_texture(
            entry,
            Some(&cached.png_bytes),
            tag_hex,
            size_px,
            dark,
            scale,
        );
        set_picture_texture(pic, tex, logical, logical);
        return;
    }

    let placeholder = render_entry_texture(entry, None, tag_hex, size_px, dark, scale);
    set_picture_texture(pic, placeholder, logical, logical);

    let slot_id = NEXT_THUMB_SLOT.fetch_add(1, Ordering::Relaxed);
    PENDING_THUMBS.with(|cell| {
        cell.borrow_mut().insert(
            slot_id,
            PendingThumb {
                view_id,
                generation,
                entry: entry.clone(),
                tag_hex,
                tags: Rc::downgrade(tags_rc),
                size_px,
                scale,
                pic: pic.downgrade(),
            },
        );
    });

    cache.request_async(
        entry.path.clone(),
        entry.mime_type.clone(),
        entry.modified_secs,
        thumb_fetch_px,
        Box::new(move |res| {
            glib::idle_add_once(move || {
                deliver_thumbnail(slot_id, view_id, generation, res);
            });
        }),
    );
}

// --- Focus & Selection Styling Helpers ---

pub fn is_view_emphasized(widget: &impl IsA<gtk::Widget>) -> bool {
    let Some(root) = widget.root() else {
        return true;
    };
    let Ok(win) = root.downcast::<gtk::Window>() else {
        return true;
    };
    if !win.is_active() {
        return false;
    }
    if let Some(focus) = gtk::prelude::RootExt::focus(&win) {
        if !focus.is_ancestor(widget)
            && focus.ancestor(gtk::Popover::static_type()).is_none()
            && (focus.is::<gtk::ListBoxRow>()
                || focus.is::<gtk::ListBox>()
                || focus.is::<gtk::Editable>()
                || focus.is::<gtk::Text>())
        {
            return false;
        }
    }
    true
}

pub fn connect_emphasis_watcher(widget: &impl IsA<gtk::Widget>, on_change: Rc<dyn Fn()>) {
    let last_emph = Rc::new(Cell::new(is_view_emphasized(widget)));
    let tracked: Rc<
        RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId, glib::SignalHandlerId)>>,
    > = Rc::new(RefCell::new(None));

    let widget_w = widget.as_ref().downgrade();
    widget.connect_root_notify(move |w| {
        if let Some((prev_win_w, h1, h2)) = tracked.borrow_mut().take() {
            if let Some(prev_win) = prev_win_w.upgrade() {
                prev_win.disconnect(h1);
                prev_win.disconnect(h2);
            }
        }
        let Some(root) = w.root() else {
            return;
        };
        let Ok(win) = root.downcast::<gtk::Window>() else {
            return;
        };

        let check = {
            let w_ref = widget_w.clone();
            let last_ref = Rc::clone(&last_emph);
            let cb_ref = Rc::clone(&on_change);
            move || {
                let Some(wid) = w_ref.upgrade() else {
                    return;
                };
                let cur = is_view_emphasized(&wid);
                if last_ref.replace(cur) != cur {
                    cb_ref();
                }
            }
        };

        let c1 = check.clone();
        let h1 = win.connect_is_active_notify(move |_| c1());
        let c2 = check;
        let h2 = win.connect_focus_widget_notify(move |_| c2());
        *tracked.borrow_mut() = Some((win.downgrade(), h1, h2));
    });
}

pub fn apply_row_selection_classes(
    row: &impl IsA<gtk::Widget>,
    selected: bool,
    emphasized: bool,
    join_above: bool,
    join_below: bool,
) {
    if selected {
        if emphasized {
            row.add_css_class("selected");
            row.remove_css_class("selected-unfocused");
        } else {
            row.remove_css_class("selected");
            row.add_css_class("selected-unfocused");
        }
        if join_above {
            row.add_css_class("finder-row-join-above");
        } else {
            row.remove_css_class("finder-row-join-above");
        }
        if join_below {
            row.add_css_class("finder-row-join-below");
        } else {
            row.remove_css_class("finder-row-join-below");
        }
    } else {
        row.remove_css_class("selected");
        row.remove_css_class("selected-unfocused");
        row.remove_css_class("finder-row-join-above");
        row.remove_css_class("finder-row-join-below");
    }
}

// --- Shared GTK Widget & CSS Helpers ---

pub fn tag_dot_css_class(name: &str) -> &'static str {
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

pub fn populate_tag_dots(container: &gtk::Box, tags: &[String], max_dots: usize) {
    clear_box(container);
    if tags.is_empty() || max_dots == 0 {
        container.set_visible(false);
        return;
    }
    for tag in tags.iter().take(max_dots) {
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("tag-dot");
        dot.add_css_class(tag_dot_css_class(tag));
        dot.set_valign(gtk::Align::Center);
        dot.set_tooltip_text(Some(tag));
        container.append(&dot);
    }
    container.set_visible(true);
}

pub fn clear_box(bx: &gtk::Box) {
    while let Some(child) = bx.first_child() {
        bx.remove(&child);
    }
}

/// Disables GTK4's `GtkViewport::scroll-to-focus` on a `ScrolledWindow`'s viewport.
///
/// Finder's file views keep focus on the container (`FlowBox` / `ListBox`) while
/// individual rows/tiles are non-focusable. Leaving `scroll-to-focus` enabled causes
/// `GtkViewport` to scroll downward to the bottom of the container on `grab_focus()`.
pub fn disable_viewport_scroll_to_focus(scrolled: &gtk::ScrolledWindow) {
    if let Some(vp) = scrolled
        .child()
        .and_then(|c| c.downcast::<gtk::Viewport>().ok())
    {
        vp.set_scroll_to_focus(false);
    }
}

fn scrolled_content_widget(scrolled: &gtk::ScrolledWindow) -> Option<gtk::Widget> {
    let child = scrolled.child()?;
    match child.downcast::<gtk::Viewport>() {
        Ok(vp) => vp.child(),
        Err(other) => Some(other),
    }
}

pub fn ensure_widget_visible_v(scrolled: &gtk::ScrolledWindow, child: &impl IsA<gtk::Widget>) {
    let Some(content) = scrolled_content_widget(scrolled) else {
        return;
    };
    let Some(rect) = child.compute_bounds(&content) else {
        return;
    };
    let vadj = scrolled.vadjustment();
    let cur = vadj.value();
    let page = vadj.page_size();
    if page <= 0.0 {
        return;
    }
    let top = rect.y() as f64;
    let bottom = top + rect.height() as f64;
    let margin = 8.0;
    if top - margin < cur {
        vadj.set_value((top - margin).max(0.0));
    } else if bottom + margin > cur + page {
        let max_val = (vadj.upper() - page).max(0.0);
        vadj.set_value((bottom + margin - page).min(max_val));
    }
}

pub fn ensure_widget_visible_h(scrolled: &gtk::ScrolledWindow, child: &impl IsA<gtk::Widget>) {
    let Some(content) = scrolled_content_widget(scrolled) else {
        return;
    };
    let Some(rect) = child.compute_bounds(&content) else {
        return;
    };
    let hadj = scrolled.hadjustment();
    let cur = hadj.value();
    let page = hadj.page_size();
    if page <= 0.0 {
        return;
    }
    let left = rect.x() as f64;
    let right = left + rect.width() as f64;
    if left < cur {
        hadj.set_value(left.max(0.0));
    } else if right > cur + page {
        let max_val = (hadj.upper() - page).max(0.0);
        hadj.set_value((right - page).min(max_val));
    }
}

pub fn save_and_restore_scroll_v(scrolled: &gtk::ScrolledWindow, preserve: bool, saved: f64) {
    let adj = scrolled.vadjustment();
    if !preserve {
        adj.set_value(0.0);
        return;
    }
    glib::idle_add_local_once(move || {
        let max_val = (adj.upper() - adj.page_size()).max(0.0);
        adj.set_value(saved.clamp(0.0, max_val));
    });
}

// --- Inline Rename Widget Helper ---

pub fn start_inline_rename(
    name_slot: &gtk::Box,
    label: &gtk::Label,
    entry_data: &FileEntry,
    renaming_flag: Rc<Cell<bool>>,
    on_commit: Rc<dyn Fn(PathBuf, String)>,
    on_restore_focus: Rc<dyn Fn()>,
) -> Rc<dyn Fn()> {
    // Remove any leftover inline entry first.
    let mut cur = name_slot.first_child();
    while let Some(child) = cur {
        let next = child.next_sibling();
        if child.downcast_ref::<gtk::Entry>().is_some() {
            name_slot.remove(&child);
        }
        cur = next;
    }

    let original_name = entry_data.name.clone();
    let path = entry_data.path.clone();
    let stem_chars = rename_stem_char_len(&original_name, entry_data.is_dir);

    let edit = gtk::Entry::new();
    edit.set_text(&original_name);
    edit.set_hexpand(true);
    edit.set_width_chars(original_name.chars().count().clamp(8, 28) as i32);

    label.set_visible(false);
    name_slot.append(&edit);
    renaming_flag.set(true);

    let finished = Rc::new(Cell::new(false));
    let has_entered = Rc::new(Cell::new(false));

    let cleanup: Rc<dyn Fn(bool)> = {
        let name_slot_w = name_slot.downgrade();
        let label_w = label.downgrade();
        let edit_w = edit.downgrade();
        let finished = Rc::clone(&finished);
        let renaming_flag = Rc::clone(&renaming_flag);
        let on_restore_focus = Rc::clone(&on_restore_focus);
        let path = path.clone();
        let original_name = original_name.clone();
        let on_commit = Rc::clone(&on_commit);
        Rc::new(move |commit: bool| {
            if finished.replace(true) {
                return;
            }
            let new_text = edit_w
                .upgrade()
                .map(|e| e.text().to_string())
                .unwrap_or_default();
            renaming_flag.set(false);
            if let (Some(slot), Some(e)) = (name_slot_w.upgrade(), edit_w.upgrade()) {
                slot.remove(&e);
            }
            if let Some(lbl) = label_w.upgrade() {
                lbl.set_visible(true);
            }
            if commit {
                if let Some(valid) = validate_inline_rename(&new_text, &original_name) {
                    on_commit(path.clone(), valid);
                }
            }
            on_restore_focus();
        })
    };

    {
        let cleanup_act = Rc::clone(&cleanup);
        edit.connect_activate(move |_| cleanup_act(true));
    }

    {
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        let cleanup_esc = Rc::clone(&cleanup);
        key_ctrl.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                cleanup_esc(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        edit.add_controller(key_ctrl);
    }

    {
        let focus_ctrl = gtk::EventControllerFocus::new();
        let entered_set = Rc::clone(&has_entered);
        focus_ctrl.connect_enter(move |_| {
            entered_set.set(true);
        });
        let entered_chk = Rc::clone(&has_entered);
        let cleanup_blur = Rc::clone(&cleanup);
        focus_ctrl.connect_leave(move |_| {
            if entered_chk.get() {
                cleanup_blur(true);
            }
        });
        edit.add_controller(focus_ctrl);
    }

    let edit_focus = edit.clone();
    glib::idle_add_local_once(move || {
        edit_focus.grab_focus();
        edit_focus.select_region(0, stem_chars);
    });

    Rc::new(move || cleanup(false))
}

pub fn widget_at_point_has_ancestor<T: glib::types::StaticType>(
    container: &impl IsA<gtk::Widget>,
    x: f64,
    y: f64,
) -> bool {
    let Some(picked) = container.pick(x, y, gtk::PickFlags::DEFAULT) else {
        return false;
    };
    picked.type_().is_a(T::static_type()) || picked.ancestor(T::static_type()).is_some()
}

pub fn widget_at_point_has_css_class(
    container: &impl IsA<gtk::Widget>,
    x: f64,
    y: f64,
    css_class: &str,
) -> bool {
    let Some(mut cur) = container.pick(x, y, gtk::PickFlags::DEFAULT) else {
        return false;
    };
    let root = container.as_ref();
    loop {
        if cur.has_css_class(css_class) {
            return true;
        }
        if &cur == root {
            return false;
        }
        let Some(parent) = cur.parent() else {
            return false;
        };
        cur = parent;
    }
}

// --- Rubber-Band / Marquee Multi-Selection ---

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarqueeRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl MarqueeRect {
    pub fn from_points(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        Self {
            x: x1.min(x2),
            y: y1.min(y2),
            width: (x2 - x1).abs(),
            height: (y2 - y1).abs(),
        }
    }

    pub fn clamped_to(self, max_w: f64, max_h: f64) -> Self {
        let max_w = max_w.max(0.0);
        let max_h = max_h.max(0.0);
        let x1 = self.x.clamp(0.0, max_w);
        let y1 = self.y.clamp(0.0, max_h);
        let x2 = (self.x + self.width).clamp(0.0, max_w);
        let y2 = (self.y + self.height).clamp(0.0, max_h);
        Self {
            x: x1,
            y: y1,
            width: (x2 - x1).max(0.0),
            height: (y2 - y1).max(0.0),
        }
    }

    pub fn intersects(&self, other: &MarqueeRect) -> bool {
        if self.width <= 0.0 || self.height <= 0.0 || other.width <= 0.0 || other.height <= 0.0 {
            return false;
        }
        self.x < other.x + other.width
            && self.x + self.width > other.x
            && self.y < other.y + other.height
            && self.y + self.height > other.y
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarqueeMode {
    Replace,
    Add,
    Toggle,
}

impl MarqueeMode {
    pub fn from_modifiers(ctrl: bool, shift: bool) -> Self {
        match (ctrl, shift) {
            (true, false) => Self::Toggle,
            (_, true) => Self::Add,
            (false, false) => Self::Replace,
        }
    }
}

pub fn compute_marquee_selection(
    visible_order: &[PathBuf],
    initial_selected: &[PathBuf],
    intersecting: &HashSet<PathBuf>,
    mode: MarqueeMode,
) -> Vec<PathBuf> {
    match mode {
        MarqueeMode::Replace => visible_order
            .iter()
            .filter(|p| intersecting.contains(*p))
            .cloned()
            .collect(),
        MarqueeMode::Add => {
            let init_set: HashSet<&PathBuf> = initial_selected.iter().collect();
            visible_order
                .iter()
                .filter(|p| init_set.contains(p) || intersecting.contains(*p))
                .cloned()
                .collect()
        }
        MarqueeMode::Toggle => {
            let init_set: HashSet<&PathBuf> = initial_selected.iter().collect();
            visible_order
                .iter()
                .filter(|p| init_set.contains(p) ^ intersecting.contains(*p))
                .cloned()
                .collect()
        }
    }
}

pub fn apply_marquee_selection(
    state: &mut SelectionState,
    visible_order: &[PathBuf],
    initial_selected: &[PathBuf],
    intersecting: &HashSet<PathBuf>,
    mode: MarqueeMode,
) -> bool {
    let next = compute_marquee_selection(visible_order, initial_selected, intersecting, mode);
    if state.selected == next {
        return false;
    }
    state.selected = next;
    state.anchor = state.selected.first().cloned();
    state.cursor = state.selected.last().cloned();
    true
}

pub fn compute_autoscroll_delta(vp_y: f64, vp_h: f64) -> f64 {
    const EDGE_ZONE: f64 = 28.0;
    const MAX_STEP: f64 = 18.0;
    if vp_h <= 0.0 {
        return 0.0;
    }
    if vp_y < EDGE_ZONE {
        let ratio = ((EDGE_ZONE - vp_y) / EDGE_ZONE).clamp(0.0, 1.5);
        -MAX_STEP * ratio
    } else if vp_y > vp_h - EDGE_ZONE {
        let ratio = ((vp_y - (vp_h - EDGE_ZONE)) / EDGE_ZONE).clamp(0.0, 1.5);
        MAX_STEP * ratio
    } else {
        0.0
    }
}

pub fn create_rubberband_overlay(canvas_box: &gtk::Box) -> (gtk::Overlay, gtk::Box) {
    let overlay = gtk::Overlay::new();
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);
    overlay.set_child(Some(canvas_box));

    let band = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    band.add_css_class("finder-rubberband");
    band.set_can_target(false);
    band.set_focusable(false);
    band.set_visible(false);

    overlay.add_overlay(&band);
    overlay.set_measure_overlay(&band, false);
    overlay.set_clip_overlay(&band, true);

    (overlay, band)
}

pub struct RubberbandCallbacks {
    pub should_ignore_press: Rc<dyn Fn(f64, f64) -> bool>,
    pub on_activate: Rc<dyn Fn()>,
    pub get_selected: Rc<dyn Fn() -> Vec<PathBuf>>,
    pub on_update: Rc<dyn Fn(MarqueeRect, &[PathBuf], MarqueeMode)>,
    pub on_end: Rc<dyn Fn(bool)>,
}

struct RubberbandInner {
    scrolled: glib::WeakRef<gtk::ScrolledWindow>,
    overlay: glib::WeakRef<gtk::Overlay>,
    band: glib::WeakRef<gtk::Box>,
    canvas_box: glib::WeakRef<gtk::Box>,
    active_rect: Rc<Cell<Option<MarqueeRect>>>,
    active: Cell<bool>,
    dragging: Cell<bool>,
    start_x: Cell<f64>,
    start_y: Cell<f64>,
    cur_x: Cell<f64>,
    cur_y: Cell<f64>,
    last_vp_y: Cell<f64>,
    mode: Cell<MarqueeMode>,
    initial_selected: RefCell<Vec<PathBuf>>,
    autoscroll_source: RefCell<Option<glib::SourceId>>,
    vadj_handler: RefCell<Option<(glib::WeakRef<gtk::Adjustment>, glib::SignalHandlerId)>>,
    callbacks: RubberbandCallbacks,
}

impl RubberbandInner {
    fn stop_autoscroll(&self) {
        if let Some(source) = self.autoscroll_source.borrow_mut().take() {
            source.remove();
        }
    }

    fn update_marquee(&self) {
        if !self.active.get() {
            return;
        }
        let (Some(canvas), Some(overlay)) = (self.canvas_box.upgrade(), self.overlay.upgrade())
        else {
            return;
        };
        let canvas_w = canvas.width().max(0) as f64;
        let canvas_h = canvas.height().max(0) as f64;
        let rect = MarqueeRect::from_points(
            self.start_x.get(),
            self.start_y.get(),
            self.cur_x.get(),
            self.cur_y.get(),
        )
        .clamped_to(canvas_w, canvas_h);

        self.active_rect.set(Some(rect));
        overlay.queue_allocate();

        let hit_rect = MarqueeRect {
            x: rect.x,
            y: rect.y,
            width: rect.width.max(1.0),
            height: rect.height.max(1.0),
        };
        let init = self.initial_selected.borrow().clone();
        (self.callbacks.on_update)(hit_rect, &init, self.mode.get());
    }

    fn ensure_autoscroll(self: &Rc<Self>) {
        if self.autoscroll_source.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !inner.active.get() {
                inner.autoscroll_source.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            let Some(scrolled) = inner.scrolled.upgrade() else {
                inner.autoscroll_source.borrow_mut().take();
                return glib::ControlFlow::Break;
            };
            let vadj = scrolled.vadjustment();
            let vp_h = vadj.page_size();
            let delta = compute_autoscroll_delta(inner.last_vp_y.get(), vp_h);
            if delta.abs() < f64::EPSILON {
                inner.autoscroll_source.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            let max_val = (vadj.upper() - vp_h).max(0.0);
            let old_val = vadj.value();
            let new_val = (old_val + delta).clamp(0.0, max_val);
            if (new_val - old_val).abs() < f64::EPSILON {
                inner.autoscroll_source.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            vadj.set_value(new_val);
            glib::ControlFlow::Continue
        });
        *self.autoscroll_source.borrow_mut() = Some(source);
    }

    fn finish(&self, completed: bool) {
        self.stop_autoscroll();
        let was_active = self.active.replace(false);
        self.dragging.set(false);
        self.initial_selected.borrow_mut().clear();
        self.active_rect.set(None);
        if let Some(band) = self.band.upgrade() {
            band.set_visible(false);
        }
        if let Some(overlay) = self.overlay.upgrade() {
            overlay.queue_allocate();
        }
        if was_active {
            (self.callbacks.on_end)(completed);
        }
    }
}

impl Drop for RubberbandInner {
    fn drop(&mut self) {
        self.stop_autoscroll();
        if let Some((adj_w, handler_id)) = self.vadj_handler.borrow_mut().take() {
            if let Some(adj) = adj_w.upgrade() {
                adj.disconnect(handler_id);
            }
        }
    }
}

pub struct RubberbandController {
    inner: Rc<RubberbandInner>,
}

impl RubberbandController {
    pub fn install(
        scrolled: &gtk::ScrolledWindow,
        overlay: &gtk::Overlay,
        band: &gtk::Box,
        canvas_box: &gtk::Box,
        callbacks: RubberbandCallbacks,
    ) -> Self {
        const DRAG_THRESHOLD: f64 = 4.0;
        let active_rect: Rc<Cell<Option<MarqueeRect>>> = Rc::new(Cell::new(None));

        {
            let band_w = band.downgrade();
            let rect_ref = Rc::clone(&active_rect);
            overlay.connect_get_child_position(move |ov, widget| {
                let target = band_w.upgrade()?;
                if widget != target.upcast_ref::<gtk::Widget>() {
                    return None;
                }
                let r = rect_ref.get()?;
                let ov_w = ov.width().max(0);
                let ov_h = ov.height().max(0);
                if ov_w == 0 || ov_h == 0 {
                    return None;
                }
                let (min_w, _, _, _) = widget.measure(gtk::Orientation::Horizontal, -1);
                let (min_h, _, _, _) = widget.measure(gtk::Orientation::Vertical, -1);
                let min_w = min_w.max(2).min(ov_w);
                let min_h = min_h.max(2).min(ov_h);
                let x = (r.x.floor() as i32).clamp(0, ov_w.saturating_sub(min_w));
                let y = (r.y.floor() as i32).clamp(0, ov_h.saturating_sub(min_h));
                let w = (r.width.ceil() as i32).max(min_w).min(ov_w - x);
                let h = (r.height.ceil() as i32).max(min_h).min(ov_h - y);
                Some(gdk::Rectangle::new(x, y, w, h))
            });
        }

        let inner = Rc::new(RubberbandInner {
            scrolled: scrolled.downgrade(),
            overlay: overlay.downgrade(),
            band: band.downgrade(),
            canvas_box: canvas_box.downgrade(),
            active_rect,
            active: Cell::new(false),
            dragging: Cell::new(false),
            start_x: Cell::new(0.0),
            start_y: Cell::new(0.0),
            cur_x: Cell::new(0.0),
            cur_y: Cell::new(0.0),
            last_vp_y: Cell::new(0.0),
            mode: Cell::new(MarqueeMode::Replace),
            initial_selected: RefCell::new(Vec::new()),
            autoscroll_source: RefCell::new(None),
            vadj_handler: RefCell::new(None),
            callbacks,
        });

        // Track scroll adjustments (auto-scroll ticks and wheel scrolling during drag)
        let vadj = scrolled.vadjustment();
        let inner_vadj = Rc::downgrade(&inner);
        let handler_id = vadj.connect_value_changed(move |adj| {
            let Some(i) = inner_vadj.upgrade() else {
                return;
            };
            if !i.active.get() {
                return;
            }
            i.cur_y.set(i.last_vp_y.get() + adj.value());
            i.update_marquee();
        });
        *inner.vadj_handler.borrow_mut() = Some((vadj.downgrade(), handler_id));

        let drag = gtk::GestureDrag::new();
        drag.set_button(1);

        {
            let weak = Rc::downgrade(&inner);
            drag.connect_drag_begin(move |gesture, sx, sy| {
                let Some(i) = weak.upgrade() else {
                    return;
                };
                if (i.callbacks.should_ignore_press)(sx, sy) {
                    i.dragging.set(false);
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                let state = gesture.current_event_state();
                let mode = MarqueeMode::from_modifiers(
                    state.contains(gdk::ModifierType::CONTROL_MASK),
                    state.contains(gdk::ModifierType::SHIFT_MASK),
                );
                let init = if mode == MarqueeMode::Replace {
                    Vec::new()
                } else {
                    (i.callbacks.get_selected)()
                };
                i.dragging.set(true);
                i.active.set(false);
                i.start_x.set(sx);
                i.start_y.set(sy);
                i.cur_x.set(sx);
                i.cur_y.set(sy);
                if let Some(s) = i.scrolled.upgrade() {
                    i.last_vp_y.set(sy - s.vadjustment().value());
                } else {
                    i.last_vp_y.set(sy);
                }
                i.mode.set(mode);
                *i.initial_selected.borrow_mut() = init;
            });
        }

        {
            let weak = Rc::downgrade(&inner);
            drag.connect_drag_update(move |gesture, dx, dy| {
                let Some(i) = weak.upgrade() else {
                    return;
                };
                if !i.dragging.get() {
                    return;
                }
                if !i.active.get() {
                    if dx.hypot(dy) < DRAG_THRESHOLD {
                        return;
                    }
                    i.active.set(true);
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    (i.callbacks.on_activate)();
                    if let Some(band) = i.band.upgrade() {
                        band.set_visible(true);
                    }
                }
                let cx = i.start_x.get() + dx;
                let cy = i.start_y.get() + dy;
                i.cur_x.set(cx);
                i.cur_y.set(cy);
                if let Some(s) = i.scrolled.upgrade() {
                    let vadj = s.vadjustment();
                    let vp_y = cy - vadj.value();
                    i.last_vp_y.set(vp_y);
                    if compute_autoscroll_delta(vp_y, vadj.page_size()).abs() > f64::EPSILON {
                        i.ensure_autoscroll();
                    } else {
                        i.stop_autoscroll();
                    }
                }
                i.update_marquee();
            });
        }

        {
            let weak = Rc::downgrade(&inner);
            drag.connect_drag_end(move |_, _, _| {
                if let Some(i) = weak.upgrade() {
                    i.finish(true);
                }
            });
        }

        {
            let weak = Rc::downgrade(&inner);
            drag.connect_cancel(move |_, _| {
                if let Some(i) = weak.upgrade() {
                    i.finish(false);
                }
            });
        }

        canvas_box.add_controller(drag);

        Self { inner }
    }

    pub fn cancel(&self) {
        self.inner.finish(false);
    }
}

pub fn extract_dropped_paths(value: &glib::Value) -> Vec<PathBuf> {
    if let Ok(file_list) = value.get::<gdk::FileList>() {
        return file_list
            .files()
            .into_iter()
            .filter_map(|f| f.path())
            .collect();
    }
    if let Ok(file) = value.get::<gio::File>() {
        return file.path().into_iter().collect();
    }
    if let Ok(text) = value.get::<String>() {
        return finder_model::parse_uri_list(&text);
    }
    Vec::new()
}

// --- Drag and Drop (gdk::FileList) Helpers ---

pub fn attach_file_drag_source(
    widget: &impl IsA<gtk::Widget>,
    item_path: PathBuf,
    get_selected: Rc<dyn Fn() -> Vec<PathBuf>>,
) {
    let drag_src = gtk::DragSource::new();
    drag_src.set_button(1);
    drag_src.set_actions(gdk::DragAction::COPY | gdk::DragAction::MOVE);

    let path_for_prep = item_path;
    drag_src.connect_prepare(move |_src, _x, _y| {
        let mut paths = get_selected();
        if !paths.iter().any(|p| p == &path_for_prep) {
            paths = vec![path_for_prep.clone()];
        }
        if paths.is_empty() {
            return None;
        }
        let gfiles: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
        let file_list = gdk::FileList::from_array(&gfiles);
        Some(gdk::ContentProvider::for_value(&file_list.to_value()))
    });

    let widget_weak = widget.as_ref().downgrade();
    drag_src.connect_drag_begin(move |src, _drag| {
        if let Some(w) = widget_weak.upgrade() {
            let paintable = gtk::WidgetPaintable::new(Some(&w));
            src.set_icon(Some(&paintable), 16, 16);
        }
    });

    widget.add_controller(drag_src);
}

fn drag_action_for_target(target: &gtk::DropTarget) -> gdk::DragAction {
    let offered = target
        .current_drop()
        .map(|d| d.actions())
        .unwrap_or(gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let ctrl = target
        .current_event_state()
        .contains(gdk::ModifierType::CONTROL_MASK);
    if ctrl && offered.contains(gdk::DragAction::COPY) {
        gdk::DragAction::COPY
    } else if offered.contains(gdk::DragAction::MOVE) {
        gdk::DragAction::MOVE
    } else if offered.contains(gdk::DragAction::COPY) {
        gdk::DragAction::COPY
    } else {
        gdk::DragAction::empty()
    }
}

pub fn attach_dir_drop_target(
    target_widget: &impl IsA<gtk::Widget>,
    highlight_widget: &impl IsA<gtk::Widget>,
    get_dest: Rc<dyn Fn() -> PathBuf>,
    on_drop_files: Rc<dyn Fn(Vec<PathBuf>, PathBuf, bool)>,
) {
    let drop_target = gtk::DropTarget::new(
        glib::Type::INVALID,
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    drop_target.set_types(&[
        gdk::FileList::static_type(),
        gio::File::static_type(),
        glib::Type::STRING,
    ]);

    let last_action = Rc::new(Cell::new(gdk::DragAction::empty()));

    let hi_enter = highlight_widget.as_ref().downgrade();
    let dest_enter = Rc::clone(&get_dest);
    let act_enter = Rc::clone(&last_action);
    drop_target.connect_enter(move |target, _x, _y| {
        if is_virtual_location(&dest_enter()) {
            act_enter.set(gdk::DragAction::empty());
            return gdk::DragAction::empty();
        }
        if let Some(w) = hi_enter.upgrade() {
            w.add_css_class("drop-target-active");
        }
        let action = drag_action_for_target(target);
        act_enter.set(action);
        action
    });

    let dest_motion = Rc::clone(&get_dest);
    let act_motion = Rc::clone(&last_action);
    drop_target.connect_motion(move |target, _x, _y| {
        if is_virtual_location(&dest_motion()) {
            act_motion.set(gdk::DragAction::empty());
            return gdk::DragAction::empty();
        }
        let action = drag_action_for_target(target);
        act_motion.set(action);
        action
    });

    let hi_leave = highlight_widget.as_ref().downgrade();
    let act_leave = Rc::clone(&last_action);
    drop_target.connect_leave(move |_target| {
        act_leave.set(gdk::DragAction::empty());
        if let Some(w) = hi_leave.upgrade() {
            w.remove_css_class("drop-target-active");
        }
    });

    let hi_drop = highlight_widget.as_ref().downgrade();
    let act_drop = Rc::clone(&last_action);
    drop_target.connect_drop(move |target, value, _x, _y| {
        if let Some(w) = hi_drop.upgrade() {
            w.remove_css_class("drop-target-active");
        }
        let sources = extract_dropped_paths(value);
        let dest = get_dest();
        let saved_action = act_drop.replace(gdk::DragAction::empty());
        let is_copy = saved_action == gdk::DragAction::COPY
            || target
                .current_drop()
                .is_some_and(|d| d.actions() == gdk::DragAction::COPY);
        if !should_accept_drop(&sources, &dest, is_copy) {
            return false;
        }
        on_drop_files(sources, dest, is_copy);
        true
    });

    target_widget.add_controller(drop_target);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| PathBuf::from("/tmp/test").join(n))
            .collect()
    }

    #[test]
    fn selection_click_ctrl_shift_and_right_click() {
        let order = paths(&["a", "b", "c", "d", "e"]);
        let mut st = SelectionState::default();

        // Single click selects "b"
        apply_click_selection(&mut st, &order, &order[1], false, false);
        assert_eq!(st.selected, vec![order[1].clone()]);

        // Shift+Click "d" selects range ["b", "c", "d"]
        apply_click_selection(&mut st, &order, &order[3], false, true);
        assert_eq!(st.selected, order[1..=3].to_vec());

        // Shift+Click "a" swings range from original anchor "b" back to ["a", "b"]
        apply_click_selection(&mut st, &order, &order[0], false, true);
        assert_eq!(st.selected, order[0..=1].to_vec());

        // Ctrl+Click "d" toggles "d" on
        apply_click_selection(&mut st, &order, &order[3], true, false);
        assert_eq!(
            st.selected,
            vec![order[0].clone(), order[1].clone(), order[3].clone()]
        );

        // Right-click on already-selected "b" preserves multi-selection
        assert!(!apply_right_click_selection(&mut st, &order, Some(&order[1])));
        assert_eq!(
            st.selected,
            vec![order[0].clone(), order[1].clone(), order[3].clone()]
        );

        // Right-click on unselected "e" selects only "e"
        assert!(apply_right_click_selection(&mut st, &order, Some(&order[4])));
        assert_eq!(st.selected, vec![order[4].clone()]);

        // Right-click on blank background clears selection
        assert!(apply_right_click_selection(&mut st, &order, None));
        assert!(st.selected.is_empty());
    }

    #[test]
    fn step_selection_clamps_and_extends() {
        let order = paths(&["a", "b", "c", "d"]);
        let mut st = SelectionState::default();

        assert_eq!(step_selection(&mut st, &order, 1, false), Some(order[0].clone()));
        assert_eq!(step_selection(&mut st, &order, 2, false), Some(order[2].clone()));
        assert_eq!(step_selection(&mut st, &order, 10, false), Some(order[3].clone()));
        assert_eq!(step_selection(&mut st, &order, -2, true), Some(order[1].clone()));
        assert_eq!(st.selected, order[1..=3].to_vec());
    }

    #[test]
    fn rename_stem_selection_handles_extensions_dirs_dotfiles_and_unicode() {
        assert_eq!(rename_stem_char_len("photo.png", false), 5);
        assert_eq!(rename_stem_char_len("archive.tar.gz", false), 11);
        assert_eq!(rename_stem_char_len("folder.v2", true), 9);
        assert_eq!(rename_stem_char_len(".bashrc", false), 7);
        assert_eq!(rename_stem_char_len(".env.local", false), 4);
        assert_eq!(rename_stem_char_len("日本語.txt", false), 3);
        assert_eq!(rename_stem_char_len("README", false), 6);
    }

    #[test]
    fn typeahead_matches_prefix_and_cycles_repeated_char() {
        let names = ["Alpha", "Apple", "Beta", "Delta"];
        assert_eq!(find_typeahead_match(&names, None, "ap"), Some(1));
        assert_eq!(find_typeahead_match(&names, Some(0), "aa"), Some(1));
        assert_eq!(find_typeahead_match(&names, Some(1), "aa"), Some(0));
        assert_eq!(find_typeahead_match(&names, None, "z"), None);
    }

    #[test]
    fn drop_validation_blocks_self_descendant_and_virtual_targets() {
        let src_dir = PathBuf::from("/tmp/work/src");
        let sub_dir = PathBuf::from("/tmp/work/src/nested");
        let other_dir = PathBuf::from("/tmp/work/dest");
        let parent_dir = PathBuf::from("/tmp/work");

        assert!(!should_accept_drop(&[src_dir.clone()], &src_dir, false));
        assert!(!should_accept_drop(&[src_dir.clone()], &sub_dir, true));
        assert!(!should_accept_drop(&[src_dir.clone()], Path::new("recents:"), true));
        assert!(!should_accept_drop(&[src_dir.clone()], Path::new("tag:Red"), false));
        assert!(!should_accept_drop(&[src_dir.clone()], &parent_dir, false));
        assert!(should_accept_drop(&[src_dir.clone()], &parent_dir, true));
        assert!(should_accept_drop(&[src_dir], &other_dir, false));
    }

    #[test]
    fn primary_tag_hex_and_logical_paintable_render_cleanly() {
        use finder_model::FileKind;
        let dir = tempfile::TempDir::new().unwrap();
        let mgr = TagManager::with_config_path(dir.path().join("tags.json"));
        let entry = FileEntry {
            name: "notes.md".to_string(),
            path: dir.path().join("notes.md"),
            kind: FileKind::Regular,
            is_dir: false,
            is_symlink: false,
            is_hidden: false,
            is_executable: false,
            is_writable: true,
            size: 42,
            modified_secs: 100,
            created_secs: 100,
            accessed_secs: 100,
            mime_type: "text/markdown".to_string(),
            kind_label: "Markdown document".to_string(),
            icon_name: "text-x-generic".to_string(),
            tags: vec!["Red".to_string(), "Blue".to_string()],
            children_count: None,
            symlink_target: None,
        };
        assert_eq!(primary_tag_hex(&entry, &mgr), Some("#FF3B30"));

        let tex = render_entry_texture(&entry, None, primary_tag_hex(&entry, &mgr), 16, true, 2);
        assert_eq!(tex.width(), 32);
        assert_eq!(tex.height(), 32);

        let lp = LogicalPaintable::new(tex, 16, 16);
        assert_eq!(lp.intrinsic_width(), 16);
        assert_eq!(lp.intrinsic_height(), 16);

        let dir_entry = FileEntry {
            name: "Docs".to_string(),
            path: dir.path().join("Docs"),
            kind: FileKind::Directory,
            is_dir: true,
            is_symlink: true,
            is_hidden: false,
            is_executable: false,
            is_writable: true,
            size: 0,
            modified_secs: 100,
            created_secs: 100,
            accessed_secs: 100,
            mime_type: "inode/directory".to_string(),
            kind_label: "Alias".to_string(),
            icon_name: "folder".to_string(),
            tags: vec!["Blue".to_string()],
            children_count: None,
            symlink_target: None,
        };
        let dir_tex =
            render_entry_texture(&dir_entry, None, primary_tag_hex(&dir_entry, &mgr), 64, false, 2);
        assert_eq!(dir_tex.width(), 128);
        lp.set_texture(dir_tex, 64, 64);
        assert_eq!(lp.intrinsic_width(), 64);
        assert_eq!(lp.intrinsic_height(), 64);
    }

    #[test]
    fn extract_dropped_paths_supports_filelist_gio_file_and_uri_list() {
        let p1 = PathBuf::from("/tmp/drop_alpha.txt");
        let p2 = PathBuf::from("/tmp/drop beta.txt");

        let gfiles = vec![gio::File::for_path(&p1), gio::File::for_path(&p2)];
        let file_list = gdk::FileList::from_array(&gfiles);
        assert_eq!(
            extract_dropped_paths(&file_list.to_value()),
            vec![p1.clone(), p2.clone()]
        );

        let single_file = gio::File::for_path(&p1);
        assert_eq!(extract_dropped_paths(&single_file.to_value()), vec![p1.clone()]);

        let uri_list = "file:///tmp/drop_alpha.txt\r\nfile:///tmp/drop%20beta.txt\r\n# comment\r\n";
        assert_eq!(extract_dropped_paths(&uri_list.to_value()), vec![p1, p2]);

        let invalid_val = 42i32.to_value();
        assert!(extract_dropped_paths(&invalid_val).is_empty());
    }

    #[test]
    fn marquee_rect_normalizes_clamps_and_intersects() {
        let r = MarqueeRect::from_points(100.0, 80.0, 40.0, 20.0);
        assert_eq!(r.x, 40.0);
        assert_eq!(r.y, 20.0);
        assert_eq!(r.width, 60.0);
        assert_eq!(r.height, 60.0);

        let clamped = MarqueeRect::from_points(-10.0, -5.0, 120.0, 90.0).clamped_to(100.0, 80.0);
        assert_eq!(clamped.x, 0.0);
        assert_eq!(clamped.y, 0.0);
        assert_eq!(clamped.width, 100.0);
        assert_eq!(clamped.height, 80.0);

        let inside = MarqueeRect {
            x: 50.0,
            y: 30.0,
            width: 20.0,
            height: 20.0,
        };
        let touching = MarqueeRect {
            x: 100.0,
            y: 20.0,
            width: 10.0,
            height: 10.0,
        };
        let zero = MarqueeRect {
            x: 50.0,
            y: 30.0,
            width: 0.0,
            height: 20.0,
        };
        assert!(r.intersects(&inside));
        assert!(!r.intersects(&touching));
        assert!(!r.intersects(&zero));
    }

    #[test]
    fn marquee_selection_modes_and_autoscroll() {
        assert_eq!(MarqueeMode::from_modifiers(false, false), MarqueeMode::Replace);
        assert_eq!(MarqueeMode::from_modifiers(false, true), MarqueeMode::Add);
        assert_eq!(MarqueeMode::from_modifiers(true, false), MarqueeMode::Toggle);
        assert_eq!(MarqueeMode::from_modifiers(true, true), MarqueeMode::Add);

        let order = paths(&["a", "b", "c", "d", "e"]);
        let init = vec![order[0].clone(), order[2].clone()];
        let hit: HashSet<PathBuf> = [order[1].clone(), order[2].clone()].into_iter().collect();

        let mut st = SelectionState::default();
        assert!(apply_marquee_selection(
            &mut st,
            &order,
            &init,
            &hit,
            MarqueeMode::Replace
        ));
        assert_eq!(st.selected, vec![order[1].clone(), order[2].clone()]);
        assert_eq!(st.anchor, Some(order[1].clone()));
        assert_eq!(st.cursor, Some(order[2].clone()));
        assert!(!apply_marquee_selection(
            &mut st,
            &order,
            &init,
            &hit,
            MarqueeMode::Replace
        ));

        let added = compute_marquee_selection(&order, &init, &hit, MarqueeMode::Add);
        assert_eq!(added, vec![order[0].clone(), order[1].clone(), order[2].clone()]);

        let toggled = compute_marquee_selection(&order, &init, &hit, MarqueeMode::Toggle);
        assert_eq!(toggled, vec![order[0].clone(), order[1].clone()]);

        assert!(compute_autoscroll_delta(5.0, 200.0) < 0.0);
        assert!(compute_autoscroll_delta(195.0, 200.0) > 0.0);
        assert_eq!(compute_autoscroll_delta(100.0, 200.0), 0.0);
        assert_eq!(compute_autoscroll_delta(10.0, 0.0), 0.0);
    }
}
