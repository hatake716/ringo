//! ミニプレーヤーウィンドウ (ダーク固定、アートワーク全面 + オーバーレイ操作)。

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::glib;

use crate::artwork::ArtSubject;
use crate::context::AppContext;
use crate::protocol::{format_time, track_key};
use crate::widgets::{circle_button, is_text_input, make_label, Artwork, ProgressLine};

pub struct MiniPlayer {
    pub window: adw::Window,
}

impl MiniPlayer {
    pub fn new(ctx: AppContext) -> Self {
        let win = adw::Window::builder()
            .title("ミニプレーヤー")
            .default_width(300)
            .default_height(300)
            .build();
        win.add_css_class("music");
        win.add_css_class("music-mini");
        win.set_size_request(240, 240);

        let overlay = gtk::Overlay::new();
        let art = Artwork::new(300, 300, 0.0, false, false);
        art.set_hexpand(true);
        art.set_vexpand(true);
        overlay.set_child(Some(&art));

        // オーバーレイ操作面
        let hud = gtk::Box::new(gtk::Orientation::Vertical, 0);
        hud.add_css_class("music-mini-hud");
        hud.set_vexpand(true);
        hud.set_hexpand(true);

        // 上部バー (ドラッグ移動ハンドル + 閉じる)
        let top = gtk::WindowHandle::new();
        let top_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top_box.set_margin_start(10);
        top_box.set_margin_end(10);
        top_box.set_margin_top(10);
        let live_badge = make_label("LIVE", &["music-mini-badge", "live"], 0.0, false);
        live_badge.set_visible(false);
        top_box.append(&live_badge);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        top_box.append(&spacer);
        let (close_btn, _) = circle_button("window-close-symbolic", "閉じる", 26, true);
        {
            let w_weak = win.downgrade();
            close_btn.connect_clicked(move |_| {
                if let Some(w) = w_weak.upgrade() {
                    w.close();
                }
            });
        }
        top_box.append(&close_btn);
        top.set_child(Some(&top_box));
        hud.append(&top);

        let mid_spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        mid_spacer.set_vexpand(true);
        hud.append(&mid_spacer);

        // 下部情報 + トランスポート + 再生位置
        let bottom = gtk::Box::new(gtk::Orientation::Vertical, 6);
        bottom.add_css_class("music-mini-bottom");
        bottom.set_margin_start(14);
        bottom.set_margin_end(14);
        bottom.set_margin_bottom(14);

        let title_lbl = make_label("再生していません", &["music-mini-title"], 0.5, true);
        let sub_lbl = make_label("", &["music-mini-subtitle"], 0.5, true);
        bottom.append(&title_lbl);
        bottom.append(&sub_lbl);

        let transport = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        transport.set_halign(gtk::Align::Center);
        let (prev_btn, _) = circle_button("music-previous-symbolic", "前へ", 34, true);
        let (play_btn, play_img) = circle_button("music-play-symbolic", "再生", 44, true);
        let (next_btn, _) = circle_button("music-next-symbolic", "次へ", 34, true);
        transport.append(&prev_btn);
        transport.append(&play_btn);
        transport.append(&next_btn);
        bottom.append(&transport);

        let progress = ProgressLine::new();
        bottom.append(&progress);

        let time_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let elapsed_lbl = make_label("0:00", &["music-mini-time", "music-numeric"], 0.0, false);
        elapsed_lbl.set_hexpand(true);
        let remain_lbl = make_label("-0:00", &["music-mini-time", "music-numeric"], 1.0, false);
        time_row.append(&elapsed_lbl);
        time_row.append(&remain_lbl);
        bottom.append(&time_row);

        hud.append(&bottom);
        overlay.add_overlay(&hud);
        win.set_content(Some(&overlay));

        // 操作接続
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

        // Space で再生/一時停止
        {
            let st = ctx.store();
            let win_w = win.downgrade();
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, keyval, _, state| {
                if keyval == gdk::Key::space && state.is_empty() {
                    if let Some(w) = win_w.upgrade() {
                        if !is_text_input(gtk::prelude::GtkWindowExt::focus(&w)) {
                            st.toggle();
                            return glib::Propagation::Stop;
                        }
                    }
                }
                glib::Propagation::Proceed
            });
            win.add_controller(keys);
        }

        let last_sig: Rc<RefCell<Option<(String, i64)>>> = Rc::new(RefCell::new(None));
        let update = {
            let ctx = ctx.clone();
            let art = art.clone();
            let title_lbl = title_lbl.clone();
            let sub_lbl = sub_lbl.clone();
            let live_badge = live_badge.clone();
            let play_img = play_img.clone();
            let progress = progress.clone();
            let elapsed_lbl = elapsed_lbl.clone();
            let remain_lbl = remain_lbl.clone();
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
                live_badge.set_visible(st.is_live());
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
            }
        };

        let u1 = update.clone();
        ctx.store().connect_status_changed(move || u1());
        let u2 = update.clone();
        ctx.store().connect_track_changed(move || u2());
        let u3 = update.clone();
        ctx.store().connect_state_changed(move || u3());
        update();

        Self { window: win }
    }
}
