//! フルスクリーンプレーヤー (外観によらずダーク固定。左: アートワーク+操作、右: 歌詞 / 次に再生)。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::artwork::ArtSubject;
use crate::context::AppContext;
use crate::panels::{LyricsPanel, QueuePanel};
use crate::protocol::{format_time, fraction_to_volume, track_key, volume_fraction};
use crate::widgets::{circle_button, make_label, toggle_circle, Artwork, ProgressLine};

#[derive(Clone)]
pub struct FullscreenPlayer {
    pub widget: gtk::Box,
    lyrics: LyricsPanel,
    queue: QueuePanel,
    side_stack: gtk::Stack,
}

impl FullscreenPlayer {
    pub fn new(ctx: AppContext, on_close: impl Fn() + 'static) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("music-fs");
        root.add_css_class("music-fullscreen");

        // 上部バー (閉じるボタン)
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        top.set_margin_start(24);
        top.set_margin_end(24);
        top.set_margin_top(16);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        top.append(&spacer);
        let (close_btn, _) = circle_button("music-fullscreen-exit-symbolic", "フルスクリーンを閉じる (Esc)", 34, true);
        close_btn.connect_clicked(move |_| on_close());
        top.append(&close_btn);
        root.append(&top);

        // 中央 2 カラム
        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 40);
        cols.set_vexpand(true);
        cols.set_hexpand(true);
        cols.set_margin_start(48);
        cols.set_margin_end(48);
        cols.set_margin_bottom(32);
        root.append(&cols);

        // 左カラム: アートワーク + 曲情報 + 再生位置 + トランスポート + 音量
        let left = gtk::Box::new(gtk::Orientation::Vertical, 14);
        left.set_valign(gtk::Align::Center);
        left.set_halign(gtk::Align::Center);
        left.set_hexpand(true);

        let art = Artwork::new(340, 340, 14.0, true, true);
        art.set_halign(gtk::Align::Center);
        left.append(&art);

        let title_lbl = make_label("再生していません", &["music-fs-title"], 0.0, true);
        title_lbl.set_size_request(340, -1);
        let sub_lbl = make_label("", &["music-fs-subtitle"], 0.0, true);
        sub_lbl.set_size_request(340, -1);
        left.append(&title_lbl);
        left.append(&sub_lbl);

        let progress = ProgressLine::new();
        progress.set_size_request(340, -1);
        left.append(&progress);

        let time_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let elapsed_lbl = make_label("0:00", &["music-fs-time", "music-numeric"], 0.0, false);
        elapsed_lbl.set_hexpand(true);
        let remain_lbl = make_label("-0:00", &["music-fs-time", "music-numeric"], 1.0, false);
        time_row.append(&elapsed_lbl);
        time_row.append(&remain_lbl);
        left.append(&time_row);

        let transport = gtk::Box::new(gtk::Orientation::Horizontal, 20);
        transport.set_halign(gtk::Align::Center);
        let (prev_btn, _) = circle_button("music-previous-symbolic", "前へ", 40, true);
        let (play_btn, play_img) = circle_button("music-play-symbolic", "再生", 52, true);
        let (next_btn, _) = circle_button("music-next-symbolic", "次へ", 40, true);
        transport.append(&prev_btn);
        transport.append(&play_btn);
        transport.append(&next_btn);
        left.append(&transport);

        let vol_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let low = gtk::Image::from_icon_name("music-volume-mute-symbolic");
        low.set_pixel_size(14);
        let vol_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01);
        vol_scale.set_draw_value(false);
        vol_scale.set_hexpand(true);
        let high = gtk::Image::from_icon_name("music-volume-symbolic");
        high.set_pixel_size(16);
        vol_row.append(&low);
        vol_row.append(&vol_scale);
        vol_row.append(&high);
        left.append(&vol_row);

        let panel_btns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        panel_btns.set_halign(gtk::Align::Center);
        let (lyr_btn, _) = toggle_circle("music-lyrics-symbolic", "歌詞", 34);
        let (q_btn, _) = toggle_circle("music-queue-symbolic", "次に再生", 34);
        lyr_btn.set_active(true);
        panel_btns.append(&lyr_btn);
        panel_btns.append(&q_btn);
        left.append(&panel_btns);

        cols.append(&left);

        // 右カラム: 歌詞 / 次に再生
        let side_stack = gtk::Stack::new();
        side_stack.add_css_class("music-fs-queue");
        side_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        side_stack.set_hexpand(true);
        side_stack.set_vexpand(true);
        let lyrics = LyricsPanel::new(ctx.clone());
        let queue = QueuePanel::new(ctx.clone());
        side_stack.add_named(&lyrics.widget, Some("lyrics"));
        side_stack.add_named(&queue.widget, Some("queue"));
        side_stack.set_visible_child_name("lyrics");
        cols.append(&side_stack);

        // 切替ボタン
        {
            let ss = side_stack.clone();
            let lyr = lyrics.clone();
            let que = queue.clone();
            let qb = q_btn.clone();
            lyr_btn.connect_toggled(move |b| {
                if b.is_active() {
                    qb.set_active(false);
                    ss.set_visible_child_name("lyrics");
                    ss.set_visible(true);
                    lyr.set_active(true);
                    que.set_active(false);
                } else if !qb.is_active() {
                    ss.set_visible(false);
                    lyr.set_active(false);
                }
            });
        }
        {
            let ss = side_stack.clone();
            let lyr = lyrics.clone();
            let que = queue.clone();
            let lb = lyr_btn.clone();
            q_btn.connect_toggled(move |b| {
                if b.is_active() {
                    lb.set_active(false);
                    ss.set_visible_child_name("queue");
                    ss.set_visible(true);
                    que.set_active(true);
                    lyr.set_active(false);
                } else if !lb.is_active() {
                    ss.set_visible(false);
                    que.set_active(false);
                }
            });
        }

        // 再生操作
        {
            let st = ctx.store();
            prev_btn.connect_clicked(move |_| st.prev());
        }
        {
            let st = ctx.store();
            play_btn.connect_clicked(move |_| st.toggle());
        }
        {
            let st = ctx.store();
            next_btn.connect_clicked(move |_| st.next());
        }
        {
            let st = ctx.store();
            progress.connect_seek(move |s| st.seek_to(s));
        }

        let vol_sync = Rc::new(Cell::new(false));
        {
            let st = ctx.store();
            let vs = Rc::clone(&vol_sync);
            vol_scale.connect_value_changed(move |sc| {
                if !vs.get() {
                    st.set_volume_db(fraction_to_volume(sc.value()));
                }
            });
        }

        let last_sig: Rc<RefCell<Option<(String, i64)>>> = Rc::new(RefCell::new(None));
        let update = {
            let ctx = ctx.clone();
            let art = art.clone();
            let title_lbl = title_lbl.clone();
            let sub_lbl = sub_lbl.clone();
            let play_img = play_img.clone();
            let progress = progress.clone();
            let elapsed_lbl = elapsed_lbl.clone();
            let remain_lbl = remain_lbl.clone();
            let vol_scale = vol_scale.clone();
            let vol_sync = Rc::clone(&vol_sync);
            let last_sig = Rc::clone(&last_sig);
            move || {
                let store = ctx.store();
                let st = store.status();
                let sig = st.track.as_ref().map(|t| (t.path.clone(), st.index));
                if *last_sig.borrow() != sig {
                    *last_sig.borrow_mut() = sig;
                    if let Some(ref tr) = st.track {
                        let k = track_key(Some(tr));
                        let kind = if tr.live { "station" } else { "track" };
                        art.set_subject(&ctx.artwork(), ArtSubject::Track(tr.clone()), &k, kind);
                    } else {
                        art.clear();
                    }
                }
                let t = st.display_title();
                title_lbl.set_text(if t.is_empty() { "再生していません" } else { &t });
                sub_lbl.set_text(&st.display_subtitle());
                play_img.set_icon_name(Some(if st.state == "playing" {
                    "music-pause-symbolic"
                } else {
                    "music-play-symbolic"
                }));
                let pos = store.position_now();
                progress.set_visible(!st.is_live() && st.track.is_some());
                progress.set_seekable(store.can_seek());
                progress.set_position(pos, st.duration);
                elapsed_lbl.set_text(&format_time(Some(pos)));
                if st.duration > 0.0 {
                    remain_lbl.set_text(&format!(
                        "-{}",
                        format_time(Some((st.duration - pos).max(0.0)))
                    ));
                } else {
                    remain_lbl.set_text("--:--");
                }
                vol_sync.set(true);
                vol_scale.set_value(volume_fraction(st.volume));
                vol_sync.set(false);
            }
        };

        let u1 = update.clone();
        ctx.store().connect_status_changed(move || u1());
        let u2 = update.clone();
        ctx.store().connect_track_changed(move || u2());
        let u3 = update.clone();
        ctx.store().connect_state_changed(move || u3());
        update();

        // 再生中のプログレス更新 tick
        {
            let ctx_t = ctx.clone();
            let prog_t = progress.clone();
            let el_t = elapsed_lbl.clone();
            let rem_t = remain_lbl.clone();
            root.add_tick_callback(move |w, _| {
                if w.is_mapped() {
                    let st = ctx_t.store().status();
                    if st.state == "playing" && !st.buffering && !st.is_live() {
                        let pos = ctx_t.store().position_now();
                        prog_t.set_position(pos, st.duration);
                        el_t.set_text(&format_time(Some(pos)));
                        if st.duration > 0.0 {
                            rem_t.set_text(&format!(
                                "-{}",
                                format_time(Some((st.duration - pos).max(0.0)))
                            ));
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
        }

        Self {
            widget: root,
            lyrics,
            queue,
            side_stack,
        }
    }

    pub fn set_active(&self, active: bool) {
        if !active {
            self.lyrics.set_active(false);
            self.queue.set_active(false);
            return;
        }
        let cur = self.side_stack.visible_child_name();
        self.lyrics.set_active(cur.as_deref() == Some("lyrics"));
        self.queue.set_active(cur.as_deref() == Some("queue"));
    }
}
