//! Root-to-CWD directory tree side menu widget for `ringo-terminal`.
//!
//! Displays the active terminal's current working directory as a tree starting from `/`,
//! supporting focused spine mode vs. full sibling mode, hidden-directory toggle, manual
//! expand/collapse, click-to-`cd`, right-click actions, and live Ringo accent tinting.
//! Unexpanded child directories are never probed to avoid blocking on slow/FUSE mounts.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use ringo_vt::Rgb;

#[allow(dead_code)]
pub const DEFAULT_SIDEBAR_WIDTH: i32 = 240;
pub const MIN_SIDEBAR_WIDTH: i32 = 170;
pub const MAX_SIDEBAR_WIDTH: i32 = 480;
const MAX_CHILDREN_PER_DIR: usize = 200;
const MAX_SCAN_ENTRIES: usize = 2000;
const INDENT_PX: i32 = 14;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRowKind {
    Directory {
        path: PathBuf,
        name: String,
        depth: usize,
        is_current: bool,
        is_ancestor: bool,
        is_expanded: bool,
        is_empty_expanded: bool,
        is_symlink: bool,
        is_hidden: bool,
    },
    Truncated {
        parent: PathBuf,
        depth: usize,
        omitted_count: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    pub kind: TreeRowKind,
    /// For each ancestor column `0..depth.saturating_sub(1)`, `true` means draw a vertical `│`.
    pub ancestor_guides: Vec<bool>,
    pub is_last_sibling: bool,
}

#[derive(Clone, Debug)]
pub struct TreeBuildOptions {
    pub show_siblings: bool,
    pub show_hidden: bool,
    pub max_children_per_dir: usize,
    pub max_scan_entries: usize,
}

impl Default for TreeBuildOptions {
    fn default() -> Self {
        Self {
            show_siblings: false,
            show_hidden: false,
            max_children_per_dir: MAX_CHILDREN_PER_DIR,
            max_scan_entries: MAX_SCAN_ENTRIES,
        }
    }
}

#[derive(Clone, Debug)]
struct DirChild {
    path: PathBuf,
    name: String,
    is_symlink: bool,
    is_hidden: bool,
}

/// Resolves `.` and `..` lexically and guarantees an absolute path starting with `/`.
pub fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                if out != Path::new("/") {
                    out.pop();
                    if out.as_os_str().is_empty() {
                        out.push("/");
                    }
                }
            }
            Component::Normal(seg) => {
                out.push(seg);
            }
            Component::Prefix(_) => {}
        }
    }
    out
}

/// Returns `["/"]` for root, or `["/", "/etc", "/etc/nixos", ...]` down to normalized `path`.
pub fn ancestor_chain(path: &Path) -> Vec<PathBuf> {
    let norm = normalize_lexical_path(path);
    let mut chain = Vec::new();
    let mut cur = PathBuf::from("/");
    chain.push(cur.clone());
    for comp in norm.components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            chain.push(cur.clone());
        }
    }
    chain
}

fn dir_entry_metadata(path: &Path) -> (bool, bool) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_hidden = name.starts_with('.');
    let is_symlink = std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    (is_symlink, is_hidden)
}

fn display_name_for_path(path: &Path) -> String {
    if path == Path::new("/") {
        "/".to_string()
    } else {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_string())
    }
}

/// Lists direct child subdirectories of `dir`, never recursing into them.
/// Uses `entry.file_type()` fast-path to avoid `stat()` on non-symlink entries.
/// Always preserves `active_child` even if hidden or past scan/display limits.
fn list_subdirectories(
    dir: &Path,
    active_child: Option<&Path>,
    opts: &TreeBuildOptions,
) -> (Vec<DirChild>, usize) {
    let mut items: Vec<DirChild> = Vec::new();
    let mut found_active = false;
    let mut scanned = 0usize;
    let mut hit_scan_limit = false;
    let mut extra_omitted = 0usize;

    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry_res in rd {
            if scanned >= opts.max_scan_entries {
                hit_scan_limit = true;
                break;
            }
            scanned += 1;
            let Ok(entry) = entry_res else {
                continue;
            };
            let entry_path = entry.path();
            let is_active = active_child.is_some_and(|ac| ac == entry_path.as_path());

            let name = entry.file_name().to_string_lossy().into_owned();
            let is_hidden = name.starts_with('.');
            if is_hidden && !opts.show_hidden && !is_active {
                continue;
            }

            let ft = entry.file_type().ok();
            let (is_dir, is_symlink) = match ft {
                Some(t) if t.is_dir() => (true, false),
                Some(t) if t.is_symlink() => (entry_path.is_dir(), true),
                Some(_) => (false, false),
                None => (entry_path.is_dir(), false),
            };
            if !is_dir && !is_active {
                continue;
            }
            if is_active {
                found_active = true;
            }
            items.push(DirChild {
                path: entry_path,
                name,
                is_symlink,
                is_hidden,
            });
        }
    }

    if let Some(ac) = active_child {
        if !found_active {
            let (is_symlink, is_hidden) = dir_entry_metadata(ac);
            items.push(DirChild {
                path: ac.to_path_buf(),
                name: display_name_for_path(ac),
                is_symlink,
                is_hidden,
            });
        }
    }

    items.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });

    let max_keep = opts.max_children_per_dir.max(1);
    let mut omitted = 0usize;
    if items.len() > max_keep {
        let active_idx = active_child.and_then(|ac| items.iter().position(|c| c.path == ac));
        if let Some(ai) = active_idx {
            if ai >= max_keep {
                let active_item = items.remove(ai);
                omitted = items.len() - (max_keep - 1);
                items.truncate(max_keep - 1);
                items.push(active_item);
            } else {
                omitted = items.len() - max_keep;
                items.truncate(max_keep);
            }
        } else {
            omitted = items.len() - max_keep;
            items.truncate(max_keep);
        }
    }

    if hit_scan_limit {
        // Re-check cheaply whether at least one unread entry exists; show a conservative count.
        extra_omitted = extra_omitted.max(1);
    }

    (items, omitted + extra_omitted)
}

/// Builds the flattened tree rows starting from `/`.
pub fn build_directory_tree(
    cwd: &Path,
    user_expanded: &HashSet<PathBuf>,
    user_collapsed: &HashSet<PathBuf>,
    opts: &TreeBuildOptions,
) -> Vec<TreeRow> {
    let norm_cwd = normalize_lexical_path(cwd);
    let chain = ancestor_chain(&norm_cwd);
    let active_set: HashSet<PathBuf> = chain.iter().cloned().collect();
    let mut active_child_of: HashMap<PathBuf, PathBuf> = HashMap::new();
    for pair in chain.windows(2) {
        active_child_of.insert(pair[0].clone(), pair[1].clone());
    }

    let mut rows = Vec::new();
    let root = PathBuf::from("/");
    let empty_guides = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        path: &Path,
        name: String,
        is_symlink: bool,
        is_hidden: bool,
        depth: usize,
        ancestor_guides: &[bool],
        is_last_sibling: bool,
        norm_cwd: &Path,
        active_set: &HashSet<PathBuf>,
        active_child_of: &HashMap<PathBuf, PathBuf>,
        user_expanded: &HashSet<PathBuf>,
        user_collapsed: &HashSet<PathBuf>,
        opts: &TreeBuildOptions,
        rows: &mut Vec<TreeRow>,
    ) {
        let is_current = path == norm_cwd;
        let is_ancestor = !is_current && active_set.contains(path);
        let is_expanded = user_expanded.contains(path)
            || (active_set.contains(path) && !user_collapsed.contains(path));

        let (children, omitted_count) = if is_expanded {
            if !opts.show_siblings && !user_expanded.contains(path) {
                if let Some(ac) = active_child_of.get(path) {
                    let (ac_symlink, ac_hidden) = dir_entry_metadata(ac);
                    (
                        vec![DirChild {
                            path: ac.clone(),
                            name: display_name_for_path(ac),
                            is_symlink: ac_symlink,
                            is_hidden: ac_hidden,
                        }],
                        0,
                    )
                } else {
                    list_subdirectories(path, None, opts)
                }
            } else {
                list_subdirectories(path, active_child_of.get(path).map(|p| p.as_path()), opts)
            }
        } else {
            (Vec::new(), 0)
        };

        let is_empty_expanded = is_expanded && children.is_empty() && omitted_count == 0;

        rows.push(TreeRow {
            kind: TreeRowKind::Directory {
                path: path.to_path_buf(),
                name,
                depth,
                is_current,
                is_ancestor,
                is_expanded,
                is_empty_expanded,
                is_symlink,
                is_hidden,
            },
            ancestor_guides: ancestor_guides.to_vec(),
            is_last_sibling,
        });

        if !is_expanded {
            return;
        }

        let mut child_guides = Vec::with_capacity(depth);
        if depth > 0 {
            child_guides.extend_from_slice(ancestor_guides);
            child_guides.push(!is_last_sibling);
        }

        let has_truncated = omitted_count > 0;
        let total_items = children.len() + usize::from(has_truncated);
        for (idx, child) in children.into_iter().enumerate() {
            let child_is_last = idx + 1 == total_items;
            visit(
                &child.path,
                child.name,
                child.is_symlink,
                child.is_hidden,
                depth + 1,
                &child_guides,
                child_is_last,
                norm_cwd,
                active_set,
                active_child_of,
                user_expanded,
                user_collapsed,
                opts,
                rows,
            );
        }

        if has_truncated {
            rows.push(TreeRow {
                kind: TreeRowKind::Truncated {
                    parent: path.to_path_buf(),
                    depth: depth + 1,
                    omitted_count,
                },
                ancestor_guides: child_guides,
                is_last_sibling: true,
            });
        }
    }

    visit(
        &root,
        "/".to_string(),
        false,
        false,
        0,
        &empty_guides,
        true,
        &norm_cwd,
        &active_set,
        &active_child_of,
        user_expanded,
        user_collapsed,
        opts,
        &mut rows,
    );

    rows
}

pub struct SidebarCallbacks {
    pub on_cd: Rc<dyn Fn(PathBuf)>,
    pub on_insert_path: Rc<dyn Fn(PathBuf)>,
    pub on_open_new_tab: Rc<dyn Fn(PathBuf)>,
    pub on_copy_path: Rc<dyn Fn(PathBuf)>,
    pub on_open_in_files: Rc<dyn Fn(PathBuf)>,
    pub on_refocus_terminal: Rc<dyn Fn()>,
    pub on_prefs_changed: Rc<dyn Fn(bool, bool)>,
}

pub struct DirectorySidebar {
    root: gtk::Box,
    path_label: gtk::Label,
    scrolled: gtk::ScrolledWindow,
    list_box: gtk::ListBox,
    current_cwd: RefCell<PathBuf>,
    user_expanded: RefCell<HashSet<PathBuf>>,
    user_collapsed: RefCell<HashSet<PathBuf>>,
    show_siblings: Cell<bool>,
    show_hidden: Cell<bool>,
    accent: Cell<Rgb>,
    dark: Cell<bool>,
    rendered_rows: RefCell<Vec<TreeRow>>,
    guide_areas: RefCell<Vec<gtk::DrawingArea>>,
    callbacks: SidebarCallbacks,
}

impl DirectorySidebar {
    pub fn new(
        initial_cwd: &Path,
        initial_show_siblings: bool,
        initial_show_hidden: bool,
        initial_visible: bool,
        accent: Rgb,
        dark: bool,
        callbacks: SidebarCallbacks,
    ) -> Rc<Self> {
        let norm_cwd = normalize_lexical_path(initial_cwd);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("ringo-term-sidebar");
        root.set_size_request(MIN_SIDEBAR_WIDTH, -1);
        root.set_vexpand(true);

        // Header bar
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        header.add_css_class("ringo-term-sidebar-header");

        let hdr_icon = gtk::Image::from_icon_name("folder-symbolic");
        hdr_icon.set_pixel_size(14);
        hdr_icon.add_css_class("dimmed");
        let hdr_title = gtk::Label::new(Some("ディレクトリ"));
        hdr_title.add_css_class("ringo-term-sidebar-title");
        hdr_title.set_hexpand(true);
        hdr_title.set_xalign(0.0);

        let siblings_btn = gtk::ToggleButton::new();
        siblings_btn.set_icon_name("view-list-symbolic");
        siblings_btn.add_css_class("flat");
        siblings_btn.add_css_class("ringo-term-sidebar-btn");
        siblings_btn.set_can_focus(false);
        siblings_btn.set_active(initial_show_siblings);
        siblings_btn.set_tooltip_text(Some("すべての兄弟ディレクトリを表示"));

        let hidden_btn = gtk::ToggleButton::new();
        hidden_btn.set_icon_name("view-reveal-symbolic");
        hidden_btn.add_css_class("flat");
        hidden_btn.add_css_class("ringo-term-sidebar-btn");
        hidden_btn.set_can_focus(false);
        hidden_btn.set_active(initial_show_hidden);
        hidden_btn.set_tooltip_text(Some("隠しディレクトリを表示"));

        let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
        refresh_btn.add_css_class("flat");
        refresh_btn.add_css_class("ringo-term-sidebar-btn");
        refresh_btn.set_can_focus(false);
        refresh_btn.set_tooltip_text(Some("更新して現在のディレクトリへ移動"));

        header.append(&hdr_icon);
        header.append(&hdr_title);
        header.append(&siblings_btn);
        header.append(&hidden_btn);
        header.append(&refresh_btn);

        // Current path subtitle
        let path_label = gtk::Label::new(Some(&norm_cwd.to_string_lossy()));
        path_label.add_css_class("ringo-term-sidebar-path");
        path_label.add_css_class("monospace");
        path_label.add_css_class("caption");
        path_label.set_ellipsize(pango::EllipsizeMode::Start);
        path_label.set_xalign(0.0);
        path_label.set_tooltip_text(Some(&norm_cwd.to_string_lossy()));

        // Tree scroll view
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scrolled.set_propagate_natural_width(false);
        scrolled.set_hexpand(true);
        scrolled.set_vexpand(true);

        let list_box = gtk::ListBox::new();
        list_box.set_selection_mode(gtk::SelectionMode::None);
        list_box.add_css_class("ringo-term-tree-list");
        scrolled.set_child(Some(&list_box));

        root.append(&header);
        root.append(&path_label);
        root.append(&scrolled);

        let this = Rc::new(Self {
            root,
            path_label,
            scrolled,
            list_box,
            current_cwd: RefCell::new(norm_cwd),
            user_expanded: RefCell::new(HashSet::new()),
            user_collapsed: RefCell::new(HashSet::new()),
            show_siblings: Cell::new(initial_show_siblings),
            show_hidden: Cell::new(initial_show_hidden),
            accent: Cell::new(accent),
            dark: Cell::new(dark),
            rendered_rows: RefCell::new(Vec::new()),
            guide_areas: RefCell::new(Vec::new()),
            callbacks,
        });

        {
            let weak = Rc::downgrade(&this);
            siblings_btn.connect_toggled(move |b| {
                if let Some(s) = weak.upgrade() {
                    s.show_siblings.set(b.is_active());
                    (s.callbacks.on_prefs_changed)(s.show_siblings.get(), s.show_hidden.get());
                    s.refresh(true);
                    (s.callbacks.on_refocus_terminal)();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            hidden_btn.connect_toggled(move |b| {
                if let Some(s) = weak.upgrade() {
                    s.show_hidden.set(b.is_active());
                    (s.callbacks.on_prefs_changed)(s.show_siblings.get(), s.show_hidden.get());
                    s.refresh(false);
                    (s.callbacks.on_refocus_terminal)();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            refresh_btn.connect_clicked(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.user_expanded.borrow_mut().clear();
                    s.user_collapsed.borrow_mut().clear();
                    s.rendered_rows.borrow_mut().clear();
                    s.refresh(true);
                    (s.callbacks.on_refocus_terminal)();
                }
            });
        }

        if initial_visible {
            this.refresh(true);
        }
        this
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.root.upcast_ref()
    }

    pub fn show_siblings(&self) -> bool {
        self.show_siblings.get()
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden.get()
    }

    pub fn set_cwd(self: &Rc<Self>, cwd: &Path) {
        let norm = normalize_lexical_path(cwd);
        let changed = *self.current_cwd.borrow() != norm;
        if !changed {
            return;
        }
        *self.current_cwd.borrow_mut() = norm.clone();
        self.user_expanded.borrow_mut().clear();
        {
            let chain = ancestor_chain(&norm);
            let mut collapsed = self.user_collapsed.borrow_mut();
            for anc in &chain {
                collapsed.remove(anc);
            }
        }
        let s = norm.to_string_lossy();
        self.path_label.set_text(&s);
        self.path_label.set_tooltip_text(Some(&s));
        self.refresh(true);
    }

    pub fn set_theme_colors(&self, accent: Rgb, dark: bool) {
        if self.accent.get() == accent && self.dark.get() == dark {
            return;
        }
        self.accent.set(accent);
        self.dark.set(dark);
        for area in self.guide_areas.borrow().iter() {
            area.queue_draw();
        }
    }

    fn toggle_expand(self: &Rc<Self>, path: &Path, currently_expanded: bool) {
        let p = path.to_path_buf();
        let active_set: HashSet<PathBuf> =
            ancestor_chain(&self.current_cwd.borrow()).into_iter().collect();
        if currently_expanded {
            self.user_expanded.borrow_mut().remove(&p);
            if active_set.contains(&p) {
                self.user_collapsed.borrow_mut().insert(p);
            }
        } else {
            self.user_collapsed.borrow_mut().remove(&p);
            self.user_expanded.borrow_mut().insert(p);
        }
        self.refresh(false);
        (self.callbacks.on_refocus_terminal)();
    }

    pub fn refresh(self: &Rc<Self>, scroll_to_current: bool) {
        let opts = TreeBuildOptions {
            show_siblings: self.show_siblings.get(),
            show_hidden: self.show_hidden.get(),
            ..TreeBuildOptions::default()
        };
        let cwd = self.current_cwd.borrow().clone();
        let rows = build_directory_tree(
            &cwd,
            &self.user_expanded.borrow(),
            &self.user_collapsed.borrow(),
            &opts,
        );

        let unchanged = *self.rendered_rows.borrow() == rows;
        if unchanged {
            if scroll_to_current {
                self.scroll_current_into_view();
            }
            return;
        }

        while let Some(child) = self.list_box.first_child() {
            self.list_box.remove(&child);
        }
        self.guide_areas.borrow_mut().clear();

        let mut current_row_widget: Option<gtk::Widget> = None;

        for row in &rows {
            match &row.kind {
                TreeRowKind::Directory {
                    path,
                    name,
                    depth,
                    is_current,
                    is_ancestor,
                    is_expanded,
                    is_empty_expanded,
                    is_symlink,
                    is_hidden,
                } => {
                    let lr = gtk::ListBoxRow::new();
                    lr.set_activatable(false);
                    lr.set_selectable(false);
                    lr.add_css_class("ringo-term-tree-row");

                    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    hbox.set_hexpand(true);

                    if *depth > 0 {
                        let da = self.make_guide_area(
                            *depth,
                            row.ancestor_guides.clone(),
                            row.is_last_sibling,
                            *is_current || *is_ancestor,
                        );
                        self.guide_areas.borrow_mut().push(da.clone());
                        hbox.append(&da);
                    }

                    let expander = gtk::Button::from_icon_name(if *is_expanded {
                        "pan-down-symbolic"
                    } else {
                        "pan-end-symbolic"
                    });
                    expander.add_css_class("flat");
                    expander.add_css_class("ringo-term-tree-expander");
                    expander.set_can_focus(false);
                    if *is_empty_expanded {
                        expander.set_opacity(0.25);
                    }
                    {
                        let weak = Rc::downgrade(self);
                        let p = path.clone();
                        let exp = *is_expanded;
                        expander.connect_clicked(move |_| {
                            if let Some(s) = weak.upgrade() {
                                s.toggle_expand(&p, exp);
                            }
                        });
                    }
                    hbox.append(&expander);

                    let item_btn = gtk::Button::new();
                    item_btn.add_css_class("flat");
                    item_btn.add_css_class("ringo-term-tree-item");
                    item_btn.set_can_focus(false);
                    item_btn.set_hexpand(true);
                    if *is_current {
                        item_btn.add_css_class("is-current");
                        current_row_widget = Some(lr.clone().upcast());
                    } else if *is_ancestor {
                        item_btn.add_css_class("is-ancestor");
                    }
                    if *is_hidden && !*is_current {
                        item_btn.add_css_class("is-hidden");
                    }

                    let inner_box = gtk::Box::new(gtk::Orientation::Horizontal, 5);
                    let icon_name = if *path == Path::new("/") {
                        "drive-harddisk-symbolic"
                    } else if *is_expanded {
                        "folder-open-symbolic"
                    } else {
                        "folder-symbolic"
                    };
                    let icon = gtk::Image::from_icon_name(icon_name);
                    icon.set_pixel_size(14);

                    let display = if *is_symlink {
                        format!("{name} ↗")
                    } else {
                        name.clone()
                    };
                    let lbl = gtk::Label::new(Some(&display));
                    lbl.set_xalign(0.0);
                    lbl.set_single_line_mode(true);
                    lbl.set_hexpand(true);

                    inner_box.append(&icon);
                    inner_box.append(&lbl);
                    item_btn.set_child(Some(&inner_box));

                    let tooltip = if *is_symlink {
                        match std::fs::read_link(path) {
                            Ok(target) => format!("{} → {}", path.display(), target.display()),
                            Err(_) => path.display().to_string(),
                        }
                    } else {
                        path.display().to_string()
                    };
                    item_btn.set_tooltip_text(Some(&tooltip));

                    // Left-click: cd if non-current, toggle expand/collapse if current
                    {
                        let weak = Rc::downgrade(self);
                        let p = path.clone();
                        let cur = *is_current;
                        let exp = *is_expanded;
                        item_btn.connect_clicked(move |_| {
                            if let Some(s) = weak.upgrade() {
                                if cur {
                                    s.toggle_expand(&p, exp);
                                } else {
                                    (s.callbacks.on_cd)(p.clone());
                                }
                            }
                        });
                    }

                    // Right-click context menu
                    {
                        let rc = gtk::GestureClick::new();
                        rc.set_button(3);
                        let weak = Rc::downgrade(self);
                        let btn_weak = item_btn.downgrade();
                        let p = path.clone();
                        rc.connect_pressed(move |_, _, x, y| {
                            let (Some(s), Some(anchor)) = (weak.upgrade(), btn_weak.upgrade()) else {
                                return;
                            };
                            s.show_context_menu(anchor.upcast_ref(), x, y, &p);
                        });
                        item_btn.add_controller(rc);
                    }

                    hbox.append(&item_btn);
                    lr.set_child(Some(&hbox));
                    self.list_box.append(&lr);
                }
                TreeRowKind::Truncated {
                    parent: _,
                    depth,
                    omitted_count,
                } => {
                    let lr = gtk::ListBoxRow::new();
                    lr.set_activatable(false);
                    lr.set_selectable(false);
                    lr.add_css_class("ringo-term-tree-row");

                    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                    if *depth > 0 {
                        let da = self.make_guide_area(
                            *depth,
                            row.ancestor_guides.clone(),
                            row.is_last_sibling,
                            false,
                        );
                        self.guide_areas.borrow_mut().push(da.clone());
                        hbox.append(&da);
                    }

                    let lbl = gtk::Label::new(Some(&format!("… 他 {omitted_count} 件")));
                    lbl.add_css_class("caption");
                    lbl.add_css_class("dimmed");
                    lbl.add_css_class("ringo-term-tree-truncated");
                    lbl.set_xalign(0.0);
                    hbox.append(&lbl);

                    lr.set_child(Some(&hbox));
                    self.list_box.append(&lr);
                }
            }
        }

        *self.rendered_rows.borrow_mut() = rows;

        if scroll_to_current {
            if let Some(target) = current_row_widget {
                self.scroll_widget_into_view(target);
            }
        }
    }

    fn make_guide_area(
        self: &Rc<Self>,
        depth: usize,
        ancestor_guides: Vec<bool>,
        is_last_sibling: bool,
        is_active_branch: bool,
    ) -> gtk::DrawingArea {
        let da = gtk::DrawingArea::new();
        da.set_content_width(depth as i32 * INDENT_PX);
        da.set_vexpand(true);
        let weak = Rc::downgrade(self);
        da.set_draw_func(move |_, cr, _w, h| {
            let Some(s) = weak.upgrade() else {
                return;
            };
            let hf = h as f64;
            let mid_y = (hf * 0.5).floor() + 0.5;
            let indent = INDENT_PX as f64;
            let dark = s.dark.get();
            let (nr, ng, nb, na) = if dark {
                (1.0, 1.0, 1.0, 0.16)
            } else {
                (0.0, 0.0, 0.0, 0.15)
            };
            let accent = s.accent.get();
            let (ar, ag, ab) = accent.to_f32();

            cr.set_line_width(1.0);

            // Vertical continuation lines for ancestor levels
            cr.set_source_rgba(nr, ng, nb, na);
            for (lvl, draw_line) in ancestor_guides.iter().enumerate() {
                if *draw_line {
                    let cx = (lvl as f64) * indent + (indent * 0.5).floor() + 0.5;
                    cr.move_to(cx, 0.0);
                    cr.line_to(cx, hf);
                }
            }
            let _ = cr.stroke();

            // Connector for this node's own depth column
            let own_lvl = depth.saturating_sub(1);
            let cx = (own_lvl as f64) * indent + (indent * 0.5).floor() + 0.5;
            let end_x = (depth as f64) * indent;
            if is_active_branch {
                cr.set_source_rgba(ar as f64, ag as f64, ab as f64, if dark { 0.72 } else { 0.65 });
            } else {
                cr.set_source_rgba(nr, ng, nb, na);
            }
            cr.move_to(cx, 0.0);
            if is_last_sibling {
                cr.line_to(cx, mid_y);
            } else {
                cr.line_to(cx, hf);
            }
            cr.move_to(cx, mid_y);
            cr.line_to(end_x, mid_y);
            let _ = cr.stroke();
        });
        da
    }

    fn show_context_menu(self: &Rc<Self>, anchor: &gtk::Widget, x: f64, y: f64, path: &Path) {
        let popover = gtk::Popover::new();
        popover.set_parent(anchor);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.set_has_arrow(false);

        let bx = gtk::Box::new(gtk::Orientation::Vertical, 2);
        bx.set_margin_top(4);
        bx.set_margin_bottom(4);
        bx.set_margin_start(4);
        bx.set_margin_end(4);

        let actions: Vec<(&str, Box<dyn Fn(PathBuf)>)> = vec![
            ("このディレクトリへ移動 (cd)", {
                let cb = Rc::clone(&self.callbacks.on_cd);
                Box::new(move |p| cb(p))
            }),
            ("パスをターミナルに挿入", {
                let cb = Rc::clone(&self.callbacks.on_insert_path);
                Box::new(move |p| cb(p))
            }),
            ("新しいタブで開く", {
                let cb = Rc::clone(&self.callbacks.on_open_new_tab);
                Box::new(move |p| cb(p))
            }),
            ("パスをコピー", {
                let cb = Rc::clone(&self.callbacks.on_copy_path);
                Box::new(move |p| cb(p))
            }),
            ("ファイルマネージャーで開く", {
                let cb = Rc::clone(&self.callbacks.on_open_in_files);
                Box::new(move |p| cb(p))
            }),
        ];

        for (label, handler) in actions {
            let lbl = gtk::Label::new(Some(label));
            lbl.set_xalign(0.0);
            lbl.set_halign(gtk::Align::Start);
            let btn = gtk::Button::new();
            btn.set_child(Some(&lbl));
            btn.set_hexpand(true);
            btn.add_css_class("flat");
            let p_pop = popover.clone();
            let path_owned = path.to_path_buf();
            btn.connect_clicked(move |_| {
                p_pop.popdown();
                handler(path_owned.clone());
            });
            bx.append(&btn);
        }

        popover.set_child(Some(&bx));
        let p_clean = popover.clone();
        popover.connect_closed(move |_| {
            p_clean.unparent();
        });
        popover.popup();
    }

    fn scroll_current_into_view(&self) {
        let mut child = self.list_box.first_child();
        while let Some(w) = child {
            if let Some(hbox) = w.first_child() {
                let mut sub = hbox.first_child();
                while let Some(sw) = sub {
                    if sw.has_css_class("is-current") {
                        self.scroll_widget_into_view(w);
                        return;
                    }
                    sub = sw.next_sibling();
                }
            }
            child = w.next_sibling();
        }
    }

    fn scroll_widget_into_view(&self, target: gtk::Widget) {
        let list_weak = self.list_box.downgrade();
        let scroll_weak = self.scrolled.downgrade();
        let target_weak = target.downgrade();
        glib::idle_add_local_once(move || {
            let (Some(list), Some(scroll), Some(row)) =
                (list_weak.upgrade(), scroll_weak.upgrade(), target_weak.upgrade())
            else {
                return;
            };
            let Some(bounds) = row.compute_bounds(&list) else {
                return;
            };
            let vadj = scroll.vadjustment();
            let top = bounds.y() as f64;
            let bottom = top + bounds.height() as f64;
            let view_top = vadj.value();
            let view_bottom = view_top + vadj.page_size();
            if top < view_top {
                vadj.set_value(top);
            } else if bottom > view_bottom && vadj.page_size() > 0.0 {
                vadj.set_value((bottom - vadj.page_size()).max(0.0));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "ringo-term-sidebar-test-{}-{}-{label}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn find_dir<'a>(rows: &'a [TreeRow], path: &Path) -> Option<(&'a TreeRow, usize, bool, bool, bool, bool, bool)> {
        rows.iter().find_map(|r| match &r.kind {
            TreeRowKind::Directory {
                path: p,
                depth,
                is_current,
                is_ancestor,
                is_expanded,
                is_empty_expanded,
                is_hidden,
                ..
            } if p == path => Some((r, *depth, *is_current, *is_ancestor, *is_expanded, *is_empty_expanded, *is_hidden)),
            _ => None,
        })
    }

    #[test]
    fn normalize_lexical_path_cases() {
        assert_eq!(normalize_lexical_path(Path::new("/")), PathBuf::from("/"));
        assert_eq!(normalize_lexical_path(Path::new("")), PathBuf::from("/"));
        assert_eq!(
            normalize_lexical_path(Path::new("/a/b/../c/./d/")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(
            normalize_lexical_path(Path::new("/../../../etc/nixos")),
            PathBuf::from("/etc/nixos")
        );
    }

    #[test]
    fn ancestor_chain_root_and_nested() {
        assert_eq!(ancestor_chain(Path::new("/")), vec![PathBuf::from("/")]);
        assert_eq!(
            ancestor_chain(Path::new("/etc/nixos/modules")),
            vec![
                PathBuf::from("/"),
                PathBuf::from("/etc"),
                PathBuf::from("/etc/nixos"),
                PathBuf::from("/etc/nixos/modules"),
            ]
        );
    }

    #[test]
    fn build_tree_focused_and_full_modes() {
        let td = TestTempDir::new("focused_full");
        let base = normalize_lexical_path(td.path());
        let alpha = base.join("alpha");
        let beta = base.join("beta");
        let alpha_child = alpha.join("sub");
        let alpha_empty = alpha.join("empty");
        std::fs::create_dir_all(&alpha_child).unwrap();
        std::fs::create_dir_all(&alpha_empty).unwrap();
        std::fs::create_dir_all(&beta).unwrap();

        let empty_set = HashSet::new();

        // Focused mode: only active ancestor spine up to alpha, plus children of alpha.
        let focused = build_directory_tree(
            &alpha,
            &empty_set,
            &empty_set,
            &TreeBuildOptions {
                show_siblings: false,
                show_hidden: false,
                ..TreeBuildOptions::default()
            },
        );
        assert!(matches!(
            &focused[0].kind,
            TreeRowKind::Directory { path, depth: 0, is_ancestor: true, is_expanded: true, .. }
            if path == Path::new("/")
        ));
        let (_, base_d, _, base_anc, base_exp, _, _) = find_dir(&focused, &base).unwrap();
        assert!(base_anc && base_exp);
        let (_, alpha_d, alpha_cur, alpha_anc, alpha_exp, _, _) = find_dir(&focused, &alpha).unwrap();
        assert_eq!(alpha_d, base_d + 1);
        assert!(alpha_cur && !alpha_anc && alpha_exp);
        assert!(find_dir(&focused, &beta).is_none());
        let (sub_row, sub_d, _, _, _, _, _) = find_dir(&focused, &alpha_child).unwrap();
        assert_eq!(sub_d, alpha_d + 1);
        assert_eq!(sub_row.ancestor_guides.len(), sub_d - 1);
        assert!(sub_row.is_last_sibling);
        let (empty_row, _, _, _, _, _, _) = find_dir(&focused, &alpha_empty).unwrap();
        assert!(!empty_row.is_last_sibling);

        // Full sibling mode: beta is also visible under base.
        let full = build_directory_tree(
            &alpha,
            &empty_set,
            &empty_set,
            &TreeBuildOptions {
                show_siblings: true,
                show_hidden: false,
                ..TreeBuildOptions::default()
            },
        );
        assert!(find_dir(&full, &beta).is_some());
        for row in &full {
            let depth = match &row.kind {
                TreeRowKind::Directory { depth, .. } | TreeRowKind::Truncated { depth, .. } => *depth,
            };
            assert_eq!(row.ancestor_guides.len(), depth.saturating_sub(1));
        }
    }

    #[test]
    fn hidden_dir_on_active_path_is_always_shown() {
        let td = TestTempDir::new("hidden");
        let base = normalize_lexical_path(td.path());
        let hidden_active = base.join(".secret");
        let hidden_child = hidden_active.join(".inner");
        let visible_child = hidden_active.join("public");
        std::fs::create_dir_all(&hidden_child).unwrap();
        std::fs::create_dir_all(&visible_child).unwrap();

        let empty_set = HashSet::new();
        let rows = build_directory_tree(
            &hidden_active,
            &empty_set,
            &empty_set,
            &TreeBuildOptions {
                show_siblings: false,
                show_hidden: false,
                ..TreeBuildOptions::default()
            },
        );
        let (_, _, is_cur, _, _, _, is_hidden) = find_dir(&rows, &hidden_active).unwrap();
        assert!(is_cur && is_hidden);
        assert!(find_dir(&rows, &visible_child).is_some());
        assert!(find_dir(&rows, &hidden_child).is_none());

        let with_hidden = build_directory_tree(
            &hidden_active,
            &empty_set,
            &empty_set,
            &TreeBuildOptions {
                show_siblings: false,
                show_hidden: true,
                ..TreeBuildOptions::default()
            },
        );
        assert!(find_dir(&with_hidden, &hidden_child).is_some());
    }

    #[test]
    fn manual_expand_and_collapse_behavior() {
        let td = TestTempDir::new("expand_collapse");
        let base = normalize_lexical_path(td.path());
        let a = base.join("a");
        let b = base.join("b");
        let b_child = b.join("nested");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b_child).unwrap();

        let mut expanded = HashSet::new();
        expanded.insert(base.clone());
        expanded.insert(b.clone());
        let collapsed = HashSet::new();
        let rows = build_directory_tree(&a, &expanded, &collapsed, &TreeBuildOptions::default());
        assert!(find_dir(&rows, &b).is_some());
        assert!(find_dir(&rows, &b_child).is_some());

        // Collapsing active parent hides its children including cwd.
        let mut collapsed = HashSet::new();
        collapsed.insert(base.clone());
        let rows_collapsed =
            build_directory_tree(&a, &HashSet::new(), &collapsed, &TreeBuildOptions::default());
        let (_, _, _, _, is_exp, _, _) = find_dir(&rows_collapsed, &base).unwrap();
        assert!(!is_exp);
        assert!(find_dir(&rows_collapsed, &a).is_none());
    }

    #[test]
    fn truncation_emits_notice_and_preserves_active_child() {
        let td = TestTempDir::new("truncate");
        let base = normalize_lexical_path(td.path());
        for name in ["a01", "a02", "a03", "a04", "z99"] {
            std::fs::create_dir_all(base.join(name)).unwrap();
        }
        let active = base.join("z99");
        let opts = TreeBuildOptions {
            show_siblings: true,
            show_hidden: false,
            max_children_per_dir: 3,
            max_scan_entries: 100,
        };
        let rows = build_directory_tree(&active, &HashSet::new(), &HashSet::new(), &opts);
        assert!(find_dir(&rows, &active).is_some());
        assert!(rows.iter().any(|r| matches!(
            &r.kind,
            TreeRowKind::Truncated { parent, omitted_count: 2, .. } if parent == &base
        )));
    }
}
