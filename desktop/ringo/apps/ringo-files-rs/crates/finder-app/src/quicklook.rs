use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use adw::prelude::*;
use finder_model::{format_item_count, format_size, tr, FileEntry};
use finder_ops::compute_total_size;
use finder_preview::{
    classify_preview, list_archive_contents, load_quicklook_text, media_metadata, pdf_page_count,
    render_pdf_page_png, PreviewCache, PreviewCategory,
};

struct QuickLookInner {
    window: adw::Window,
    _preview_cache: Rc<PreviewCache>,
    on_open: Rc<dyn Fn(PathBuf)>,
    on_step: Rc<dyn Fn(i32)>,
    title_label: gtk::Label,
    counter_label: gtk::Label,
    prev_btn: gtk::Button,
    next_btn: gtk::Button,
    open_btn: gtk::Button,
    body_box: gtk::Box,
    footer_label: gtk::Label,
    current_path: RefCell<Option<PathBuf>>,
    generation: Cell<u64>,
    active_cancel: RefCell<Option<Arc<AtomicBool>>>,
    active_media: RefCell<Option<gtk::MediaStream>>,
}

pub struct QuickLookWindow {
    pub window: adw::Window,
    inner: Rc<QuickLookInner>,
}

fn clear_box(bx: &gtk::Box) {
    while let Some(child) = bx.first_child() {
        bx.remove(&child);
    }
}

fn format_media_time(us: i64) -> String {
    if us <= 0 {
        return "0:00".to_string();
    }
    let total_secs = (us / 1_000_000) as u64;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

fn build_summary_card(entry: &FileEntry, subtitle_override: Option<&str>) -> (gtk::Box, gtk::Label) {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 12);
    outer.set_halign(gtk::Align::Center);
    outer.set_valign(gtk::Align::Center);
    outer.set_hexpand(true);
    outer.set_vexpand(true);
    outer.set_margin_top(24);
    outer.set_margin_bottom(24);
    outer.set_margin_start(24);
    outer.set_margin_end(24);

    let icon_name = if entry.icon_name.is_empty() {
        if entry.is_dir {
            "folder"
        } else {
            "text-x-generic"
        }
    } else {
        &entry.icon_name
    };
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(84);
    outer.append(&img);

    let name_lbl = gtk::Label::new(Some(&entry.name));
    name_lbl.add_css_class("title-2");
    name_lbl.set_wrap(true);
    name_lbl.set_justify(gtk::Justification::Center);
    outer.append(&name_lbl);

    let kind_text = if entry.kind_label.is_empty() {
        entry.mime_type.as_str()
    } else {
        entry.kind_label.as_str()
    };
    let kind_lbl = gtk::Label::new(Some(kind_text));
    kind_lbl.add_css_class("finder-muted");
    outer.append(&kind_lbl);

    let size_text = subtitle_override
        .map(str::to_string)
        .unwrap_or_else(|| entry.formatted_size());
    let size_lbl = gtk::Label::new(Some(&size_text));
    size_lbl.add_css_class("caption");
    outer.append(&size_lbl);

    let modified_lbl = gtk::Label::new(Some(&format!(
        "{}: {}",
        tr("Modified"),
        entry.formatted_modified()
    )));
    modified_lbl.add_css_class("finder-muted");
    outer.append(&modified_lbl);

    if let Some(parent) = entry.path.parent() {
        let loc_lbl = gtk::Label::new(Some(&parent.display().to_string()));
        loc_lbl.add_css_class("finder-muted");
        loc_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
        loc_lbl.set_max_width_chars(48);
        outer.append(&loc_lbl);
    }

    (outer, size_lbl)
}

impl QuickLookInner {
    fn stop_active_work(&self) {
        if let Some(flag) = self.active_cancel.borrow_mut().take() {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(stream) = self.active_media.borrow_mut().take() {
            stream.set_playing(false);
        }
    }

    fn show_entry(&self, entry: &FileEntry, index: usize, total: usize) {
        self.stop_active_work();
        let gen = self.generation.get().wrapping_add(1);
        self.generation.set(gen);

        *self.current_path.borrow_mut() = Some(entry.path.clone());
        self.window.set_title(Some(&entry.name));
        self.title_label.set_text(&entry.name);

        let total_display = total.max(1);
        let idx_display = (index + 1).min(total_display);
        self.counter_label
            .set_text(&format!("{idx_display} / {total_display}"));
        self.prev_btn.set_sensitive(total > 1);
        self.next_btn.set_sensitive(total > 1);
        self.open_btn.set_sensitive(true);
        self.footer_label.set_text(&format!(
            "{}  •  {}",
            entry.formatted_size(),
            entry.formatted_modified()
        ));

        clear_box(&self.body_box);

        let category = classify_preview(&entry.path, &entry.mime_type, entry.is_dir);
        match category {
            PreviewCategory::AnimatedImage => {
                let gfile = gio::File::for_path(&entry.path);
                let pic = gtk::Picture::for_file(&gfile);
                pic.set_content_fit(gtk::ContentFit::Contain);
                pic.set_can_shrink(true);
                pic.set_hexpand(true);
                pic.set_vexpand(true);
                self.body_box.append(&pic);
            }
            PreviewCategory::Image | PreviewCategory::Svg => {
                let pic = gtk::Picture::new();
                pic.set_content_fit(gtk::ContentFit::Contain);
                pic.set_can_shrink(true);
                pic.set_hexpand(true);
                pic.set_vexpand(true);
                self.body_box.append(&pic);

                let path = entry.path.clone();
                let entry_fallback = entry.clone();
                let pic_weak = pic.downgrade();
                let body_weak = self.body_box.downgrade();
                let gen_ref = self.generation.clone();
                let expected_gen = gen;
                glib::spawn_future_local(async move {
                    let bytes_res = gio::spawn_blocking(move || std::fs::read(&path)).await;
                    if gen_ref.get() != expected_gen {
                        return;
                    }
                    let Some(pic) = pic_weak.upgrade() else {
                        return;
                    };
                    match bytes_res {
                        Ok(Ok(bytes)) => {
                            let gbytes = glib::Bytes::from_owned(bytes);
                            if let Ok(tex) = gdk::Texture::from_bytes(&gbytes) {
                                pic.set_paintable(Some(&tex));
                            } else {
                                pic.set_file(Some(&gio::File::for_path(&entry_fallback.path)));
                            }
                        }
                        _ => {
                            if let Some(body) = body_weak.upgrade() {
                                clear_box(&body);
                                let (card, _) = build_summary_card(&entry_fallback, None);
                                body.append(&card);
                            }
                        }
                    }
                });
            }
            PreviewCategory::Video => {
                let gfile = gio::File::for_path(&entry.path);
                let video = gtk::Video::for_file(Some(&gfile));
                video.set_autoplay(true);
                video.set_hexpand(true);
                video.set_vexpand(true);

                if let Some(stream) = video.media_stream() {
                    *self.active_media.borrow_mut() = Some(stream.clone());
                    let body_weak = self.body_box.downgrade();
                    let entry_fallback = entry.clone();
                    let meta = media_metadata(&entry.path);
                    stream.connect_error_notify(move |st| {
                        if st.error().is_some() {
                            if let Some(body) = body_weak.upgrade() {
                                clear_box(&body);
                                let info = meta.as_ref().and_then(|m| {
                                    m.codec.as_ref().map(|c| format!("Codec: {c}"))
                                });
                                let (card, _) =
                                    build_summary_card(&entry_fallback, info.as_deref());
                                body.append(&card);
                            }
                        }
                    });
                    self.body_box.append(&video);
                } else {
                    let (card, _) = build_summary_card(entry, None);
                    self.body_box.append(&card);
                }
            }
            PreviewCategory::Audio => {
                let gfile = gio::File::for_path(&entry.path);
                let media = gtk::MediaFile::for_file(&gfile);
                let stream: gtk::MediaStream = media.clone().upcast();
                *self.active_media.borrow_mut() = Some(stream.clone());

                let card = gtk::Box::new(gtk::Orientation::Vertical, 14);
                card.set_halign(gtk::Align::Center);
                card.set_valign(gtk::Align::Center);
                card.set_hexpand(true);
                card.set_vexpand(true);
                card.set_margin_start(32);
                card.set_margin_end(32);

                let icon = gtk::Image::from_icon_name("audio-x-generic-symbolic");
                icon.set_pixel_size(76);
                card.append(&icon);

                let title = gtk::Label::new(Some(&entry.name));
                title.add_css_class("title-2");
                title.set_wrap(true);
                card.append(&title);

                if let Some(meta) = media_metadata(&entry.path) {
                    let mut parts = Vec::new();
                    if let Some(d) = meta.duration_secs {
                        parts.push(format!("{}:{:02}", d / 60, d % 60));
                    }
                    if let Some(c) = meta.codec {
                        parts.push(c);
                    }
                    if !parts.is_empty() {
                        let meta_lbl = gtk::Label::new(Some(&parts.join("  •  ")));
                        meta_lbl.add_css_class("finder-muted");
                        card.append(&meta_lbl);
                    }
                }

                let controls = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                controls.set_halign(gtk::Align::Center);
                let play_btn = gtk::Button::from_icon_name("media-playback-pause-symbolic");
                play_btn.add_css_class("circular");

                let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
                scale.set_width_request(280);
                scale.set_draw_value(false);

                let time_lbl = gtk::Label::new(Some("0:00 / 0:00"));
                time_lbl.add_css_class("finder-muted");
                time_lbl.set_width_chars(13);

                controls.append(&play_btn);
                controls.append(&scale);
                controls.append(&time_lbl);
                card.append(&controls);

                let stream_btn = stream.clone();
                play_btn.connect_clicked(move |_| {
                    stream_btn.set_playing(!stream_btn.is_playing());
                });

                let play_btn_weak = play_btn.downgrade();
                stream.connect_playing_notify(move |st| {
                    if let Some(btn) = play_btn_weak.upgrade() {
                        btn.set_icon_name(if st.is_playing() {
                            "media-playback-pause-symbolic"
                        } else {
                            "media-playback-start-symbolic"
                        });
                    }
                });

                let syncing = Rc::new(Cell::new(false));
                let scale_weak = scale.downgrade();
                let time_weak = time_lbl.downgrade();
                let syncing_ts = Rc::clone(&syncing);
                let update_progress = move |st: &gtk::MediaStream| {
                    let dur = st.duration();
                    let ts = st.timestamp();
                    if let Some(lbl) = time_weak.upgrade() {
                        lbl.set_text(&format!(
                            "{} / {}",
                            format_media_time(ts),
                            format_media_time(dur)
                        ));
                    }
                    if let Some(sc) = scale_weak.upgrade() {
                        syncing_ts.set(true);
                        if dur > 0 {
                            sc.set_range(0.0, dur as f64);
                            sc.set_value((ts.clamp(0, dur)) as f64);
                        } else {
                            sc.set_range(0.0, 1.0);
                            sc.set_value(0.0);
                        }
                        syncing_ts.set(false);
                    }
                };
                let up_ts = update_progress.clone();
                stream.connect_timestamp_notify(move |st| up_ts(st));
                stream.connect_duration_notify(move |st| update_progress(st));

                let stream_seek = stream.clone();
                let syncing_seek = Rc::clone(&syncing);
                scale.connect_change_value(move |_, _, val| {
                    if !syncing_seek.get() && stream_seek.duration() > 0 {
                        stream_seek.seek((val.max(0.0)) as i64);
                    }
                    glib::Propagation::Proceed
                });

                stream.set_playing(true);
                self.body_box.append(&card);
            }
            PreviewCategory::Pdf => {
                let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
                outer.set_hexpand(true);
                outer.set_vexpand(true);

                let nav_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                nav_bar.set_halign(gtk::Align::Center);
                nav_bar.set_margin_top(6);
                let prev_page = gtk::Button::from_icon_name("go-previous-symbolic");
                let page_lbl = gtk::Label::new(Some("1 / 1"));
                page_lbl.add_css_class("finder-muted");
                let next_page = gtk::Button::from_icon_name("go-next-symbolic");
                prev_page.set_sensitive(false);
                next_page.set_sensitive(false);
                nav_bar.append(&prev_page);
                nav_bar.append(&page_lbl);
                nav_bar.append(&next_page);
                outer.append(&nav_bar);

                let scroll = gtk::ScrolledWindow::new();
                scroll.set_hexpand(true);
                scroll.set_vexpand(true);
                let pic = gtk::Picture::new();
                pic.set_content_fit(gtk::ContentFit::Contain);
                pic.set_can_shrink(true);
                pic.set_hexpand(true);
                pic.set_vexpand(true);
                scroll.set_child(Some(&pic));
                outer.append(&scroll);
                self.body_box.append(&outer);

                let cur_page = Rc::new(Cell::new(0usize));
                let total_pages = Rc::new(Cell::new(1usize));
                let path = entry.path.clone();
                let entry_fallback = entry.clone();

                let load_page = {
                    let path = path.clone();
                    let pic_weak = pic.downgrade();
                    let page_lbl_weak = page_lbl.downgrade();
                    let prev_weak = prev_page.downgrade();
                    let next_weak = next_page.downgrade();
                    let body_weak = self.body_box.downgrade();
                    let cur_page = Rc::clone(&cur_page);
                    let total_pages = Rc::clone(&total_pages);
                    let gen_val = gen;
                    let ql_gen = self.generation.clone();
                    move |page: usize| {
                        cur_page.set(page);
                        let tot = total_pages.get().max(1);
                        if let Some(lbl) = page_lbl_weak.upgrade() {
                            lbl.set_text(&format!("{} / {tot}", page + 1));
                        }
                        if let Some(b) = prev_weak.upgrade() {
                            b.set_sensitive(page > 0);
                        }
                        if let Some(b) = next_weak.upgrade() {
                            b.set_sensitive(page + 1 < tot);
                        }
                        let path_bg = path.clone();
                        let pic_w = pic_weak.clone();
                        let body_w = body_weak.clone();
                        let fb = entry_fallback.clone();
                        let gen_chk = ql_gen.clone();
                        glib::spawn_future_local(async move {
                            let res =
                                gio::spawn_blocking(move || render_pdf_page_png(&path_bg, page, 1200))
                                    .await;
                            if gen_chk.get() != gen_val {
                                return;
                            }
                            match res {
                                Ok(Ok(png)) => {
                                    if let Some(p) = pic_w.upgrade() {
                                        if let Ok(tex) =
                                            gdk::Texture::from_bytes(&glib::Bytes::from_owned(png))
                                        {
                                            p.set_paintable(Some(&tex));
                                        }
                                    }
                                }
                                _ => {
                                    if let Some(body) = body_w.upgrade() {
                                        clear_box(&body);
                                        let (card, _) = build_summary_card(&fb, None);
                                        body.append(&card);
                                    }
                                }
                            }
                        });
                    }
                };

                let lp_prev = load_page.clone();
                let cp_prev = Rc::clone(&cur_page);
                prev_page.connect_clicked(move |_| {
                    let p = cp_prev.get();
                    if p > 0 {
                        lp_prev(p - 1);
                    }
                });

                let lp_next = load_page.clone();
                let cp_next = Rc::clone(&cur_page);
                let tp_next = Rc::clone(&total_pages);
                next_page.connect_clicked(move |_| {
                    let p = cp_next.get();
                    if p + 1 < tp_next.get() {
                        lp_next(p + 1);
                    }
                });

                let path_cnt = path;
                let tp_set = Rc::clone(&total_pages);
                let gen_cnt = self.generation.clone();
                glib::spawn_future_local(async move {
                    let count = gio::spawn_blocking(move || pdf_page_count(&path_cnt))
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or(1)
                        .max(1);
                    if gen_cnt.get() != gen {
                        return;
                    }
                    tp_set.set(count);
                    load_page(0);
                });
            }
            PreviewCategory::Text => {
                let scroll = gtk::ScrolledWindow::new();
                scroll.set_hexpand(true);
                scroll.set_vexpand(true);

                let tv = gtk::TextView::new();
                tv.set_editable(false);
                tv.set_cursor_visible(false);
                tv.set_monospace(true);
                tv.set_wrap_mode(gtk::WrapMode::WordChar);
                tv.add_css_class("finder-quicklook-text");
                tv.buffer().set_text(&tr("Loading..."));
                scroll.set_child(Some(&tv));
                self.body_box.append(&scroll);

                let path = entry.path.clone();
                let entry_fallback = entry.clone();
                let tv_weak = tv.downgrade();
                let footer_weak = self.footer_label.downgrade();
                let body_weak = self.body_box.downgrade();
                let gen_ref = self.generation.clone();
                glib::spawn_future_local(async move {
                    let res =
                        gio::spawn_blocking(move || load_quicklook_text(&path, 256 * 1024)).await;
                    if gen_ref.get() != gen {
                        return;
                    }
                    match res {
                        Ok(Ok(text)) => {
                            let lines = text.lines().count();
                            if let Some(v) = tv_weak.upgrade() {
                                v.buffer().set_text(&text);
                            }
                            if let Some(f) = footer_weak.upgrade() {
                                f.set_text(&format!(
                                    "{lines} {}  •  {}",
                                    tr("lines"),
                                    entry_fallback.formatted_size()
                                ));
                            }
                        }
                        _ => {
                            if let Some(body) = body_weak.upgrade() {
                                clear_box(&body);
                                let (card, _) = build_summary_card(&entry_fallback, None);
                                body.append(&card);
                            }
                        }
                    }
                });
            }
            PreviewCategory::Archive => {
                let scroll = gtk::ScrolledWindow::new();
                scroll.set_hexpand(true);
                scroll.set_vexpand(true);

                let model = gtk::StringList::new(&[]);
                let selection = gtk::NoSelection::new(Some(model.clone()));
                let factory = gtk::SignalListItemFactory::new();
                factory.connect_setup(|_, obj| {
                    let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                    let lbl = gtk::Label::new(None);
                    lbl.set_xalign(0.0);
                    lbl.set_ellipsize(pango::EllipsizeMode::Middle);
                    lbl.set_margin_top(4);
                    lbl.set_margin_bottom(4);
                    lbl.set_margin_start(8);
                    lbl.set_margin_end(8);
                    item.set_child(Some(&lbl));
                });
                factory.connect_bind(|_, obj| {
                    let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                    if let (Some(str_obj), Some(lbl)) = (
                        item.item().and_downcast::<gtk::StringObject>(),
                        item.child().and_downcast::<gtk::Label>(),
                    ) {
                        lbl.set_text(&str_obj.string());
                    }
                });

                let col_view = gtk::ColumnView::new(Some(selection));
                let col = gtk::ColumnViewColumn::new(Some(&tr("Archive Contents")), Some(factory));
                col.set_expand(true);
                col_view.append_column(&col);
                scroll.set_child(Some(&col_view));
                self.body_box.append(&scroll);

                let path = entry.path.clone();
                let entry_fallback = entry.clone();
                let model_weak = model.downgrade();
                let footer_weak = self.footer_label.downgrade();
                let body_weak = self.body_box.downgrade();
                let gen_ref = self.generation.clone();
                glib::spawn_future_local(async move {
                    let res =
                        gio::spawn_blocking(move || list_archive_contents(&path, 500)).await;
                    if gen_ref.get() != gen {
                        return;
                    }
                    match res {
                        Ok(Ok(lines)) => {
                            let count = lines.len();
                            if let Some(m) = model_weak.upgrade() {
                                let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
                                m.splice(0, 0, &refs);
                            }
                            if let Some(f) = footer_weak.upgrade() {
                                f.set_text(&format!(
                                    "{}  •  {}",
                                    format_item_count(count),
                                    entry_fallback.formatted_size()
                                ));
                            }
                        }
                        _ => {
                            if let Some(body) = body_weak.upgrade() {
                                clear_box(&body);
                                let (card, _) = build_summary_card(&entry_fallback, None);
                                body.append(&card);
                            }
                        }
                    }
                });
            }
            PreviewCategory::Directory | PreviewCategory::Binary => {
                let initial = if entry.is_dir {
                    Some(tr("Calculating…").into_owned())
                } else {
                    None
                };
                let (card, size_lbl) = build_summary_card(entry, initial.as_deref());
                self.body_box.append(&card);

                if entry.is_dir {
                    let cancel = Arc::new(AtomicBool::new(false));
                    *self.active_cancel.borrow_mut() = Some(Arc::clone(&cancel));
                    let cancel_bg = Arc::clone(&cancel);
                    let path_bg = entry.path.clone();
                    let lbl_weak = size_lbl.downgrade();
                    let footer_weak = self.footer_label.downgrade();
                    let gen_ref = self.generation.clone();
                    glib::spawn_future_local(async move {
                        let Ok((bytes, items)) =
                            gio::spawn_blocking(move || compute_total_size(&[path_bg], &cancel_bg))
                                .await
                        else {
                            return;
                        };
                        if cancel.load(Ordering::Relaxed) || gen_ref.get() != gen {
                            return;
                        }
                        let summary =
                            format!("{} ({})", format_size(bytes), format_item_count(items));
                        if let Some(lbl) = lbl_weak.upgrade() {
                            lbl.set_text(&summary);
                        }
                        if let Some(f) = footer_weak.upgrade() {
                            f.set_text(&summary);
                        }
                    });
                }
            }
        }

        self.window.present();
    }
}

impl QuickLookWindow {
    pub fn new(
        parent: &gtk::Window,
        preview_cache: Rc<PreviewCache>,
        on_open: Rc<dyn Fn(PathBuf)>,
        on_step: Rc<dyn Fn(i32)>,
    ) -> Self {
        let window = adw::Window::builder()
            .transient_for(parent)
            .title("Quick Look")
            .default_width(780)
            .default_height(580)
            .hide_on_close(true)
            .build();
        window.add_css_class("finder-quicklook");

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.add_css_class("finder-quicklook-header");
        header.set_show_start_title_buttons(false);
        header.set_show_end_title_buttons(false);

        let prev_btn = gtk::Button::from_icon_name("go-previous-symbolic");
        prev_btn.add_css_class("finder-capsule-btn");
        prev_btn.set_tooltip_text(Some(&tr("Previous")));

        let next_btn = gtk::Button::from_icon_name("go-next-symbolic");
        next_btn.add_css_class("finder-capsule-btn");
        next_btn.set_tooltip_text(Some(&tr("Next")));

        let counter_label = gtk::Label::new(Some("1 / 1"));
        counter_label.add_css_class("finder-muted");
        counter_label.set_margin_start(6);

        let nav_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        nav_box.append(&prev_btn);
        nav_box.append(&next_btn);
        nav_box.append(&counter_label);
        header.pack_start(&nav_box);

        let title_label = gtk::Label::new(Some(&tr("Quick Look")));
        title_label.add_css_class("heading");
        title_label.set_ellipsize(pango::EllipsizeMode::Middle);
        header.set_title_widget(Some(&title_label));

        let close_btn = gtk::Button::from_icon_name("window-close-symbolic");
        close_btn.add_css_class("finder-capsule-btn");
        close_btn.set_tooltip_text(Some(&tr("Close")));

        let open_btn = gtk::Button::with_label(&tr("Open"));
        open_btn.add_css_class("finder-capsule-btn");
        open_btn.add_css_class("suggested-action");

        header.pack_end(&close_btn);
        header.pack_end(&open_btn);
        toolbar_view.add_top_bar(&header);

        let body_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body_box.add_css_class("finder-quicklook-body");
        body_box.set_hexpand(true);
        body_box.set_vexpand(true);
        toolbar_view.set_content(Some(&body_box));

        let footer_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer_box.add_css_class("finder-quicklook-footer");
        let footer_label = gtk::Label::new(None);
        footer_label.set_xalign(0.0);
        footer_label.set_hexpand(true);
        footer_box.append(&footer_label);
        toolbar_view.add_bottom_bar(&footer_box);

        window.set_content(Some(&toolbar_view));

        let inner = Rc::new(QuickLookInner {
            window: window.clone(),
            _preview_cache: preview_cache,
            on_open,
            on_step,
            title_label,
            counter_label,
            prev_btn: prev_btn.clone(),
            next_btn: next_btn.clone(),
            open_btn: open_btn.clone(),
            body_box,
            footer_label,
            current_path: RefCell::new(None),
            generation: Cell::new(0),
            active_cancel: RefCell::new(None),
            active_media: RefCell::new(None),
        });

        let inner_prev = Rc::clone(&inner);
        prev_btn.connect_clicked(move |_| (inner_prev.on_step)(-1));

        let inner_next = Rc::clone(&inner);
        next_btn.connect_clicked(move |_| (inner_next.on_step)(1));

        let inner_open = Rc::clone(&inner);
        open_btn.connect_clicked(move |_| {
            if let Some(path) = inner_open.current_path.borrow().clone() {
                (inner_open.on_open)(path);
            }
        });

        let inner_close_btn = Rc::clone(&inner);
        close_btn.connect_clicked(move |_| {
            inner_close_btn.stop_active_work();
            inner_close_btn.window.set_visible(false);
        });

        let inner_hide = Rc::clone(&inner);
        window.connect_close_request(move |w| {
            inner_hide.stop_active_work();
            w.set_visible(false);
            glib::Propagation::Stop
        });

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        let inner_key = Rc::clone(&inner);
        key_ctrl.connect_key_pressed(move |_, key, _, _| match key {
            gdk::Key::space | gdk::Key::Escape => {
                inner_key.stop_active_work();
                inner_key.window.set_visible(false);
                glib::Propagation::Stop
            }
            gdk::Key::Left | gdk::Key::Up => {
                (inner_key.on_step)(-1);
                glib::Propagation::Stop
            }
            gdk::Key::Right | gdk::Key::Down => {
                (inner_key.on_step)(1);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        window.add_controller(key_ctrl);

        Self { window, inner }
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_visible()
    }

    pub fn close(&self) {
        self.inner.stop_active_work();
        self.window.set_visible(false);
    }

    pub fn show_entry(&self, entry: &FileEntry, index: usize, total: usize) {
        self.inner.show_entry(entry, index, total);
    }
}
