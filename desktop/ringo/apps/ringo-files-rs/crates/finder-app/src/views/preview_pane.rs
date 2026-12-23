use std::cell::{Cell, RefCell};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::Rc;

use finder_model::{format_size, format_timestamp, tr, FileEntry, TagManager};
use finder_preview::{classify_preview, PreviewCache, PreviewCategory};
use gtk::prelude::*;

use crate::artwork::{self, VectorIcon};
use crate::glass;

use super::common::{
    apply_entry_artwork, clear_box, invalidate_view_thumbnails, make_artwork_picture,
    muted_chevron_color, next_view_id, set_picture_texture, tag_dot_css_class, view_scale,
};
use super::ViewHostCallbacks;

pub fn format_posix_mode(mode: u32, is_dir: bool, is_symlink: bool) -> String {
    let prefix = if is_symlink {
        'l'
    } else if is_dir {
        'd'
    } else {
        '-'
    };
    let bit = |mask: u32, ch: char| if (mode & mask) != 0 { ch } else { '-' };
    format!(
        "{prefix}{}{}{}{}{}{}{}{}{}",
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        bit(0o100, 'x'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        bit(0o010, 'x'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        bit(0o001, 'x'),
    )
}

fn format_entry_permissions(entry: &FileEntry) -> String {
    if let Ok(meta) = std::fs::symlink_metadata(&entry.path) {
        return format_posix_mode(meta.permissions().mode(), entry.is_dir, entry.is_symlink);
    }
    let fallback_mode = if entry.is_dir {
        0o755
    } else if entry.is_executable {
        0o755
    } else if entry.is_writable {
        0o644
    } else {
        0o444
    };
    format_posix_mode(fallback_mode, entry.is_dir, entry.is_symlink)
}

fn probe_image_dimensions(entry: &FileEntry) -> Option<(i32, i32)> {
    let cat = classify_preview(&entry.path, &entry.mime_type, entry.is_dir);
    if !matches!(
        cat,
        PreviewCategory::Image | PreviewCategory::Svg | PreviewCategory::AnimatedImage
    ) {
        return None;
    }
    let (_, w, h) = gdk_pixbuf::Pixbuf::file_info(&entry.path)?;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

pub struct PreviewInspector {
    pub root: gtk::Box,
    body: gtk::Box,
    preview_cache: Rc<PreviewCache>,
    tags: Rc<RefCell<TagManager>>,
    callbacks: ViewHostCallbacks,
    on_tags_changed: Rc<dyn Fn()>,
    view_id: u64,
    generation: Cell<u64>,
    last_entries: RefCell<Vec<FileEntry>>,
}

impl PreviewInspector {
    pub fn new(
        preview_cache: Rc<PreviewCache>,
        tags: Rc<RefCell<TagManager>>,
        callbacks: ViewHostCallbacks,
        on_tags_changed: Rc<dyn Fn()>,
    ) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("finder-preview-pane");
        root.set_width_request(300);
        root.set_hexpand(false);
        root.set_vexpand(true);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_hexpand(true);
        scroll.set_vexpand(true);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.set_hexpand(true);
        body.set_valign(gtk::Align::Start);
        scroll.set_child(Some(&body));
        root.append(&scroll);

        let inspector = Rc::new(Self {
            root,
            body,
            preview_cache,
            tags,
            callbacks,
            on_tags_changed,
            view_id: next_view_id(),
            generation: Cell::new(0),
            last_entries: RefCell::new(Vec::new()),
        });
        inspector.render_empty();
        inspector
    }

    pub fn update_selection(&self, entries: &[FileEntry]) {
        *self.last_entries.borrow_mut() = entries.to_vec();
        let next_gen = self.generation.get().wrapping_add(1);
        self.generation.set(next_gen);
        invalidate_view_thumbnails(self.view_id, next_gen);
        clear_box(&self.body);

        match entries.len() {
            0 => self.render_empty(),
            1 => self.render_single(&entries[0], next_gen),
            _ => self.render_multiple(entries),
        }
    }

    pub fn refresh_tags(&self) {
        let current = self.last_entries.borrow().clone();
        if !current.is_empty() {
            self.update_selection(&current);
        }
    }

    pub fn refresh_theme(&self) {
        let current = self.last_entries.borrow().clone();
        self.update_selection(&current);
    }

    fn render_empty(&self) {
        let box_empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        box_empty.set_valign(gtk::Align::Center);
        box_empty.set_halign(gtk::Align::Center);
        box_empty.set_margin_top(48);

        let dark = glass::read_theme_state().dark;
        let scale = view_scale(&self.root);
        let icon = make_artwork_picture(48, 48);
        let tex = artwork::render_vector_icon_texture(
            VectorIcon::Info,
            muted_chevron_color(dark),
            48,
            scale,
        );
        set_picture_texture(&icon, tex, 48, 48);
        box_empty.append(&icon);

        let lbl = gtk::Label::new(Some(&tr("No Selection")));
        lbl.add_css_class("finder-muted");
        box_empty.append(&lbl);

        self.body.append(&box_empty);
    }

    fn render_multiple(&self, entries: &[FileEntry]) {
        let header = gtk::Box::new(gtk::Orientation::Vertical, 6);
        header.set_halign(gtk::Align::Center);
        header.set_margin_top(20);

        let dark = glass::read_theme_state().dark;
        let scale = view_scale(&self.root);
        let icon = make_artwork_picture(64, 64);
        let tex = artwork::render_vector_icon_texture(
            VectorIcon::Document,
            artwork::accent_color(dark),
            64,
            scale,
        );
        set_picture_texture(&icon, tex, 64, 64);
        header.append(&icon);

        let title = gtk::Label::new(Some(&format!("{} {}", entries.len(), tr("items"))));
        title.add_css_class("title-4");
        title.set_margin_top(6);
        header.append(&title);

        let total_bytes: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
        let sub = gtk::Label::new(Some(&format_size(total_bytes)));
        sub.add_css_class("finder-muted");
        header.append(&sub);
        self.body.append(&header);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_halign(gtk::Align::Center);
        actions.set_margin_top(12);

        let info_btn = make_action_link(&tr("Get Info"));
        let paths: Vec<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
        let tags_ref = Rc::clone(&self.tags);
        let on_tags = Rc::clone(&self.on_tags_changed);
        let root_w = self.root.downgrade();
        info_btn.connect_clicked(move |_| {
            let parent = root_w
                .upgrade()
                .and_then(|w| w.root())
                .and_downcast::<gtk::Window>();
            let on_tags_cb = Rc::clone(&on_tags);
            crate::dialogs::show_get_info_dialog(
                parent.as_ref(),
                paths.clone(),
                Rc::clone(&tags_ref),
                Box::new(move || on_tags_cb()),
            );
        });
        actions.append(&info_btn);
        self.body.append(&actions);
    }

    fn render_single(&self, entry: &FileEntry, gen: u64) {
        let scale = view_scale(&self.root);

        // Centered 180px high-res artwork icon or Polaroid photo preview
        let preview_pic = make_artwork_picture(180, 180);
        preview_pic.set_margin_top(8);
        preview_pic.set_margin_bottom(8);
        self.body.append(&preview_pic);

        apply_entry_artwork(
            &self.preview_cache,
            self.view_id,
            gen,
            entry,
            &self.tags,
            180,
            360,
            scale,
            &preview_pic,
        );

        let title_lbl = gtk::Label::new(Some(&entry.name));
        title_lbl.add_css_class("title-4");
        title_lbl.set_wrap(true);
        title_lbl.set_wrap_mode(pango::WrapMode::WordChar);
        title_lbl.set_justify(gtk::Justification::Center);
        title_lbl.set_halign(gtk::Align::Center);
        title_lbl.set_selectable(true);
        self.body.append(&title_lbl);

        let kind_str = if entry.kind_label.is_empty() {
            entry.mime_type.as_str()
        } else {
            entry.kind_label.as_str()
        };
        let sub_text = if entry.is_dir {
            kind_str.to_string()
        } else {
            format!("{kind_str} – {}", entry.formatted_size())
        };
        let subtitle = gtk::Label::new(Some(&sub_text));
        subtitle.add_css_class("finder-muted");
        subtitle.set_wrap(true);
        subtitle.set_justify(gtk::Justification::Center);
        subtitle.set_halign(gtk::Align::Center);
        self.body.append(&subtitle);

        // "情報" / "Information" bold section header
        let info_header = gtk::Label::new(Some(&tr("Information")));
        info_header.add_css_class("heading");
        info_header.set_xalign(0.0);
        info_header.set_margin_top(14);
        info_header.set_margin_bottom(2);
        self.body.append(&info_header);

        let info_rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
        info_rows.set_hexpand(true);

        let created_text = if entry.created_secs > 0 {
            format_timestamp(entry.created_secs)
        } else {
            "--".to_string()
        };
        info_rows.append(&build_info_row(&tr("Created"), &created_text));
        info_rows.append(&build_info_row(&tr("Modified"), &entry.formatted_modified()));

        if let Some((w, h)) = probe_image_dimensions(entry) {
            info_rows.append(&build_info_row(&tr("Dimensions"), &format!("{w} × {h}")));
        }

        info_rows.append(&build_info_row(
            &tr("Permissions"),
            &format_entry_permissions(entry),
        ));

        if entry.is_symlink {
            let target = entry
                .symlink_target
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "--".to_string());
            info_rows.append(&build_info_row(&tr("Original Item"), &target));
        }

        self.body.append(&info_rows);

        // Tags pills when present
        let live_tags = self.tags.borrow_mut().tags_for(&entry.path);
        let tags_list = if live_tags.is_empty() {
            entry.tags.clone()
        } else {
            live_tags
        };
        if !tags_list.is_empty() {
            let flow = gtk::FlowBox::new();
            flow.set_selection_mode(gtk::SelectionMode::None);
            flow.set_row_spacing(4);
            flow.set_column_spacing(4);
            flow.set_margin_top(6);
            for tag in &tags_list {
                let pill = gtk::Box::new(gtk::Orientation::Horizontal, 5);
                pill.add_css_class("tag-pill");
                let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                dot.add_css_class("tag-dot");
                dot.add_css_class(tag_dot_css_class(tag));
                dot.set_valign(gtk::Align::Center);
                let lbl = gtk::Label::new(Some(&tr(tag)));
                pill.append(&dot);
                pill.append(&lbl);
                flow.insert(&pill, -1);
            }
            self.body.append(&flow);
        }

        // Compact action links cleanly at bottom
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_halign(gtk::Align::Center);
        actions.set_margin_top(10);

        let ql_btn = make_action_link(&tr("Quick Look"));
        let root_ql = self.root.downgrade();
        ql_btn.connect_clicked(move |btn| {
            if btn.activate_action("win.quick-look", None).is_err()
                && btn.activate_action("win.quicklook", None).is_err()
            {
                if let Some(root) = root_ql.upgrade() {
                    let _ = root.activate_action("app.quick-look", None);
                }
            }
        });
        actions.append(&ql_btn);

        let info_btn = make_action_link(&tr("Get Info"));
        let info_path = entry.path.clone();
        let tags_ref = Rc::clone(&self.tags);
        let on_tags = Rc::clone(&self.on_tags_changed);
        let root_info = self.root.downgrade();
        info_btn.connect_clicked(move |_| {
            let parent = root_info
                .upgrade()
                .and_then(|w| w.root())
                .and_downcast::<gtk::Window>();
            let on_tags_cb = Rc::clone(&on_tags);
            crate::dialogs::show_get_info_dialog(
                parent.as_ref(),
                vec![info_path.clone()],
                Rc::clone(&tags_ref),
                Box::new(move || on_tags_cb()),
            );
        });
        actions.append(&info_btn);

        let open_btn = make_action_link(&tr("Open"));
        let open_path = entry.path.clone();
        let is_dir = entry.is_dir;
        let cb_open = self.callbacks.clone();
        open_btn.connect_clicked(move |_| {
            if is_dir {
                (cb_open.on_navigate)(open_path.clone());
            } else {
                (cb_open.on_open)(open_path.clone());
            }
        });
        actions.append(&open_btn);

        self.body.append(&actions);
    }
}

fn make_action_link(label: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.set_has_frame(false);
    btn.add_css_class("flat");
    btn.add_css_class("finder-crumb");
    btn
}

fn build_info_row(key: &str, value: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("finder-info-row");
    row.set_hexpand(true);

    let k = gtk::Label::new(Some(key));
    k.set_xalign(0.0);
    k.set_valign(gtk::Align::Center);
    k.add_css_class("finder-muted");
    row.append(&k);

    let v = gtk::Label::new(Some(value));
    v.set_xalign(1.0);
    v.set_valign(gtk::Align::Center);
    v.set_hexpand(true);
    v.set_ellipsize(pango::EllipsizeMode::End);
    v.set_selectable(true);
    v.set_tooltip_text(Some(value));
    row.append(&v);

    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_mode_formats_like_finder() {
        assert_eq!(format_posix_mode(0o755, true, false), "drwxr-xr-x");
        assert_eq!(format_posix_mode(0o644, false, false), "-rw-r--r--");
        assert_eq!(format_posix_mode(0o777, false, true), "lrwxrwxrwx");
    }
}
