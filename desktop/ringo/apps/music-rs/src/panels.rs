//! 右パネル: 歌詞 (LyricsPanel) と 次に再生 (QueuePanel)。幅 300、サイドバーと同じ地。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::context::AppContext;
use crate::protocol::{lyrics_query, Lyrics};
use crate::widgets::{empty_state, loading_state, make_label, make_wrapped_label, TrackRowHandle};

const HISTORY_ROWS: usize = 10;
const EMPTY_NEXT: &str = "次に再生する曲はありません";
const RESHUFFLE_NOTE: &str = "このあとシャッフルし直して続けて再生します";

fn panel_top() -> gtk::WindowHandle {
    let wh = gtk::WindowHandle::new();
    wh.add_css_class("music-panel-top");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_size_request(-1, 38);
    wh.set_child(Some(&spacer));
    wh
}

// ---------------------------------------------------------------------------
// LyricsPanel

struct LyricsInner {
    ctx: AppContext,
    active: bool,
    query: Option<(String, String, Option<String>)>,
    lyrics: Option<Lyrics>,
    line_buttons: Vec<gtk::Button>,
    current: isize,
    token: u64,
    tick_id: Option<gtk::TickCallbackId>,
    stack: gtk::Stack,
    scroller: gtk::ScrolledWindow,
    lines_holder: gtk::Box,
    empty_desc: gtk::Label,
}

#[derive(Clone)]
pub struct LyricsPanel {
    pub widget: gtk::Box,
    inner: Rc<RefCell<LyricsInner>>,
}

impl LyricsPanel {
    pub fn new(ctx: AppContext) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("music-panel");
        root.add_css_class("music-lyrics-panel");
        root.append(&panel_top());

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(180);
        stack.set_vexpand(true);
        root.append(&stack);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::External);
        scroller.add_css_class("music-lyrics-scroller");

        let lines_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        lines_box.add_css_class("music-lyrics");
        let lines_holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        lines_box.append(&lines_holder);
        scroller.set_child(Some(&lines_box));
        stack.add_named(&scroller, Some("lines"));

        let loading = loading_state("歌詞を探しています…");
        stack.add_named(&loading, Some("loading"));

        let (empty_box, empty_desc, _) = empty_state("music-lyrics-symbolic", "歌詞が見つかりません", "", None);
        empty_box.add_css_class("music-panel-empty");
        stack.add_named(&empty_box, Some("empty"));
        stack.set_visible_child_name("empty");

        let inner = Rc::new(RefCell::new(LyricsInner {
            ctx: ctx.clone(),
            active: false,
            query: None,
            lyrics: None,
            line_buttons: Vec::new(),
            current: -2,
            token: 0,
            tick_id: None,
            stack,
            scroller,
            lines_holder,
            empty_desc,
        }));

        let panel = Self {
            widget: root.clone(),
            inner: Rc::clone(&inner),
        };

        {
            let p = panel.clone();
            ctx.store().connect_track_changed(move || p.refresh(false));
        }
        {
            let p = panel.clone();
            ctx.store().connect_state_changed(move || p.update_ticking());
        }
        {
            let p = panel.clone();
            ctx.store().connect_connection_changed(move || p.refresh(false));
        }
        {
            let p = panel.clone();
            root.connect_map(move |_| {
                if p.inner.borrow().active {
                    p.refresh(false);
                }
                p.update_ticking();
            });
        }
        {
            let p = panel.clone();
            root.connect_unmap(move |_| p.stop_ticking());
        }
        panel
    }

    pub fn set_active(&self, active: bool) {
        {
            let mut b = self.inner.borrow_mut();
            if b.active == active {
                return;
            }
            b.active = active;
            if !active {
                b.token += 1;
                b.query = None;
            }
        }
        if active {
            self.refresh(true);
        }
        self.update_ticking();
    }

    fn refresh(&self, force: bool) {
        let (active, ctx, prev_q) = {
            let b = self.inner.borrow();
            (b.active, b.ctx.clone(), b.query.clone())
        };
        if !active {
            return;
        }
        let store = ctx.store();
        if !store.connected() || !store.supports("lyrics") {
            let b = self.inner.borrow();
            b.empty_desc.set_text("cliamp に接続すると歌詞を表示します");
            b.empty_desc.set_visible(true);
            b.stack.set_visible_child_name("empty");
            return;
        }
        let st = store.status();
        let Some((artist, title)) = lyrics_query(st.track.as_ref(), &st.stream_title) else {
            let mut b = self.inner.borrow_mut();
            b.query = None;
            b.lyrics = None;
            b.empty_desc.set_text("再生中の曲の歌詞を表示します");
            b.empty_desc.set_visible(true);
            b.stack.set_visible_child_name("empty");
            return;
        };
        let sid = st.track.as_ref().and_then(|t| t.spotify_id());
        let q = (artist.clone(), title.clone(), sid.clone());
        if !force && prev_q.as_ref() == Some(&q) {
            return;
        }
        let token = {
            let mut b = self.inner.borrow_mut();
            b.query = Some(q);
            b.token += 1;
            b.stack.set_visible_child_name("loading");
            b.token
        };

        let p = self.clone();
        ctx.catalog()
            .lyrics_result(&artist, &title, sid.as_deref(), false, move |res| {
                if p.inner.borrow().token != token {
                    return;
                }
                match res {
                    Ok(Some(lyr)) if !lyr.lines.is_empty() => p.show_lyrics(lyr),
                    Ok(_) => {
                        let mut b = p.inner.borrow_mut();
                        b.lyrics = None;
                        b.empty_desc.set_text("この曲の歌詞は見つかりませんでした");
                        b.empty_desc.set_visible(true);
                        b.stack.set_visible_child_name("empty");
                    }
                    Err(resp) => {
                        let mut b = p.inner.borrow_mut();
                        b.lyrics = None;
                        b.empty_desc.set_text(&resp.message());
                        b.empty_desc.set_visible(true);
                        b.stack.set_visible_child_name("empty");
                    }
                }
            });
    }

    fn show_lyrics(&self, lyrics: Lyrics) {
        {
            let mut b = self.inner.borrow_mut();
            while let Some(c) = b.lines_holder.first_child() {
                b.lines_holder.remove(&c);
            }
            b.line_buttons.clear();
            b.current = -2;
            let synced = lyrics.synced;
            let store = b.ctx.store();
            for line in &lyrics.lines {
                let btn = gtk::Button::new();
                btn.add_css_class("music-lyric-line");
                btn.add_css_class("flat");
                if !synced {
                    btn.add_css_class("unsynced");
                    btn.set_can_target(false);
                }
                btn.set_can_focus(synced);
                btn.set_focus_on_click(false);
                let text = if line.text.is_empty() { "♪" } else { &line.text };
                let lbl = make_wrapped_label(text, &["music-lyric-text"], 0.0, 0);
                btn.set_child(Some(&lbl));
                if synced {
                    let t = line.t;
                    let st = store.clone();
                    btn.connect_clicked(move |_| st.seek_to(t));
                }
                b.lines_holder.append(&btn);
                b.line_buttons.push(btn);
            }
            b.lyrics = Some(lyrics);
            b.stack.set_visible_child_name("lines");
        }
        self.sync_line();
        self.update_ticking();
    }

    fn sync_line(&self) {
        let scroll_to = {
            let mut b = self.inner.borrow_mut();
            let Some(ref lyr) = b.lyrics else { return };
            if !lyr.synced {
                return;
            }
            let pos = b.ctx.store().position_now();
            let idx = lyr.index_at(pos);
            if idx == b.current {
                return;
            }
            b.current = idx;
            for (i, btn) in b.line_buttons.iter().enumerate() {
                let ii = i as isize;
                if ii == idx {
                    btn.add_css_class("active");
                    btn.remove_css_class("past");
                } else if ii < idx {
                    btn.remove_css_class("active");
                    btn.add_css_class("past");
                } else {
                    btn.remove_css_class("active");
                    btn.remove_css_class("past");
                }
            }
            if idx >= 0 {
                b.line_buttons.get(idx as usize).and_then(|btn| {
                    btn.compute_bounds(&b.lines_holder).map(|bounds| {
                        let vadj = b.scroller.vadjustment();
                        let target = (bounds.y() as f64 - vadj.page_size() / 3.0).max(0.0);
                        (vadj, target)
                    })
                })
            } else {
                None
            }
        };
        if let Some((vadj, target)) = scroll_to {
            vadj.set_value(target);
        }
    }

    fn update_ticking(&self) {
        let want = {
            let b = self.inner.borrow();
            b.active
                && self.widget.is_mapped()
                && b.lyrics.as_ref().map(|l| l.synced).unwrap_or(false)
                && b.ctx.store().status().state == "playing"
        };
        let has = self.inner.borrow().tick_id.is_some();
        if want && !has {
            let p = self.clone();
            let id = self.widget.add_tick_callback(move |_, _| {
                p.sync_line();
                glib::ControlFlow::Continue
            });
            self.inner.borrow_mut().tick_id = Some(id);
        } else if !want && has {
            self.stop_ticking();
        }
    }

    fn stop_ticking(&self) {
        if let Some(id) = self.inner.borrow_mut().tick_id.take() {
            id.remove();
        }
    }
}

// ---------------------------------------------------------------------------
// QueuePanel

struct QueueData {
    ctx: AppContext,
    active: Cell<bool>,
    syncing: Cell<bool>,
    shuffle_btn: gtk::ToggleButton,
    repeat_btn: gtk::ToggleButton,
    content_box: gtk::Box,
    rows: RefCell<Vec<Rc<TrackRowHandle>>>,
}

#[derive(Clone)]
pub struct QueuePanel {
    pub widget: gtk::Box,
    d: Rc<QueueData>,
}

impl QueuePanel {
    pub fn new(ctx: AppContext) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("music-panel");
        root.add_css_class("music-queue-panel");
        root.append(&panel_top());

        let modes = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        modes.add_css_class("music-queue-modes");
        modes.set_homogeneous(true);
        modes.set_margin_start(14);
        modes.set_margin_end(14);
        modes.set_margin_bottom(10);

        let shuffle_btn = gtk::ToggleButton::with_label("シャッフル");
        shuffle_btn.add_css_class("music-panel-toggle");
        let repeat_btn = gtk::ToggleButton::with_label("リピート");
        repeat_btn.add_css_class("music-panel-toggle");
        modes.append(&shuffle_btn);
        modes.append(&repeat_btn);
        root.append(&modes);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.add_css_class("music-queue-scroller");

        let content_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content_box.set_margin_bottom(96);
        scroller.set_child(Some(&content_box));
        root.append(&scroller);

        let d = Rc::new(QueueData {
            ctx: ctx.clone(),
            active: Cell::new(false),
            syncing: Cell::new(false),
            shuffle_btn: shuffle_btn.clone(),
            repeat_btn: repeat_btn.clone(),
            content_box,
            rows: RefCell::new(Vec::new()),
        });

        let panel = Self {
            widget: root,
            d: Rc::clone(&d),
        };

        {
            let p = panel.clone();
            shuffle_btn.connect_toggled(move |b| {
                if !p.d.syncing.get() {
                    p.d.ctx.store().set_shuffle(b.is_active());
                }
            });
        }
        {
            let p = panel.clone();
            repeat_btn.connect_clicked(move |_| {
                if !p.d.syncing.get() {
                    p.d.ctx.store().cycle_repeat();
                    p.sync_modes();
                }
            });
        }
        {
            let p = panel.clone();
            ctx.store().connect_playlist_changed(move || p.rebuild());
        }
        {
            let p = panel.clone();
            ctx.store().connect_history_changed(move || p.rebuild());
        }
        {
            let p = panel.clone();
            ctx.store().connect_status_changed(move || p.sync_modes());
        }

        panel.sync_modes();
        panel
    }

    pub fn set_active(&self, active: bool) {
        self.d.active.set(active);
        if active {
            self.rebuild();
            self.sync_modes();
        }
    }

    fn sync_modes(&self) {
        let st = self.d.ctx.store().status();
        self.d.syncing.set(true);
        self.d.shuffle_btn.set_active(st.shuffle);
        self.d.repeat_btn.set_active(st.repeat != "off");
        self.d.repeat_btn.set_label(match st.repeat.as_str() {
            "one" => "1 曲リピート",
            "all" => "すべてリピート",
            _ => "リピート",
        });
        self.d.syncing.set(false);
    }

    fn rebuild(&self) {
        if !self.d.active.get() {
            return;
        }
        while let Some(c) = self.d.content_box.first_child() {
            self.d.content_box.remove(&c);
        }
        self.d.rows.borrow_mut().clear();

        let ctx = self.d.ctx.clone();
        let store = ctx.store();
        let pl = store.playlist();
        let artwork = ctx.artwork();
        let mut new_rows = Vec::new();

        // 履歴 (最近再生した最大 10 曲)
        let hist = store.history();
        if !hist.is_empty() {
            let hdr = make_label("履歴", &["music-queue-heading"], 0.0, false);
            hdr.set_margin_start(14);
            self.d.content_box.append(&hdr);

            let lb = gtk::ListBox::new();
            lb.add_css_class("music-track-list");
            lb.add_css_class("music-queue-list");
            lb.set_selection_mode(gtk::SelectionMode::Single);
            for track in hist.iter().take(HISTORY_ROWS).rev() {
                let c = ctx.clone();
                let t = track.clone();
                let row_h = TrackRowHandle::new(
                    &artwork,
                    track.clone(),
                    "queue",
                    None,
                    None,
                    false,
                    None,
                    Rc::new(move || Some(c.track_menu(t.clone(), None, ""))),
                );
                row_h.row.add_css_class("history");
                lb.append(&row_h.row);
                new_rows.push(row_h);
            }
            let c_act = ctx.clone();
            let h_tracks: Vec<_> = hist.iter().take(HISTORY_ROWS).rev().cloned().collect();
            lb.connect_row_activated(move |_, row| {
                let idx = row.index() as usize;
                if let Some(tr) = h_tracks.get(idx) {
                    c_act.play_now(tr);
                }
            });
            self.d.content_box.append(&lb);
        }

        // 待ち行列 (queue)
        if !pl.queue.is_empty() {
            let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            hdr_row.set_margin_start(14);
            hdr_row.set_margin_end(14);
            let h = make_label("次に再生", &["music-queue-heading"], 0.0, false);
            h.set_hexpand(true);
            hdr_row.append(&h);
            let clear_btn = gtk::Button::with_label("消去");
            clear_btn.add_css_class("music-link-button");
            clear_btn.set_has_frame(false);
            {
                let st = store.clone();
                clear_btn.connect_clicked(move |_| {
                    st.queue_edit("clear", None, None, None, None);
                });
            }
            hdr_row.append(&clear_btn);
            self.d.content_box.append(&hdr_row);

            let lb = gtk::ListBox::new();
            lb.add_css_class("music-track-list");
            lb.add_css_class("music-queue-list");
            let mut q_indices = Vec::new();
            for &idx in &pl.queue {
                let Some(track) = pl.track_at(idx) else {
                    continue;
                };
                let c = ctx.clone();
                let t = track.clone();
                let row_h = TrackRowHandle::new(
                    &artwork,
                    track.clone(),
                    "queue",
                    None,
                    Some(idx),
                    false,
                    None,
                    Rc::new(move || Some(c.track_menu(t.clone(), Some(idx), "queue"))),
                );
                lb.append(&row_h.row);
                new_rows.push(row_h);
                q_indices.push(idx);
            }
            let st_act = store.clone();
            lb.connect_row_activated(move |_, row| {
                if let Some(&idx) = q_indices.get(row.index() as usize) {
                    st_act.play_queued(idx, None);
                }
            });
            self.d.content_box.append(&lb);
        }

        // 次に来る曲 (up_next)
        let next_title = if pl.queue.is_empty() {
            "次に再生".to_string()
        } else if !pl.source.name.is_empty() {
            pl.source.name.clone()
        } else {
            "再生中のリスト".to_string()
        };
        let hdr = make_label(&next_title, &["music-queue-heading"], 0.0, true);
        hdr.set_margin_start(14);
        hdr.set_margin_end(14);
        self.d.content_box.append(&hdr);

        if pl.up_next.is_empty() {
            let note = if store.continues_by_reshuffle() {
                RESHUFFLE_NOTE
            } else {
                EMPTY_NEXT
            };
            let lbl = make_wrapped_label(note, &["music-queue-note"], 0.0, 2);
            lbl.set_margin_start(14);
            lbl.set_margin_end(14);
            self.d.content_box.append(&lbl);
        } else {
            let lb = gtk::ListBox::new();
            lb.add_css_class("music-track-list");
            lb.add_css_class("music-queue-list");
            let mut u_indices = Vec::new();
            for &idx in pl.up_next.iter().take(60) {
                let Some(track) = pl.track_at(idx) else {
                    continue;
                };
                let c = ctx.clone();
                let t = track.clone();
                let row_h = TrackRowHandle::new(
                    &artwork,
                    track.clone(),
                    "queue",
                    None,
                    Some(idx),
                    false,
                    None,
                    Rc::new(move || Some(c.track_menu(t.clone(), Some(idx), "nowplaying"))),
                );
                lb.append(&row_h.row);
                new_rows.push(row_h);
                u_indices.push((idx, track.path.clone()));
            }
            let st_act = store.clone();
            lb.connect_row_activated(move |_, row| {
                if let Some((idx, path)) = u_indices.get(row.index() as usize) {
                    st_act.play_index(*idx, Some(path), None);
                }
            });
            self.d.content_box.append(&lb);
        }
        *self.d.rows.borrow_mut() = new_rows;
    }
}
