//! 最近再生した項目ページ。

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;

use crate::context::AppContext;
use crate::pages::PageScaffold;
use crate::protocol::{track_key, Source, Track};
use crate::widgets::{capsule_button, empty_state, page_title, TrackRowHandle};

pub fn build(ctx: &AppContext) -> adw::NavigationPage {
    let sc = PageScaffold::new("最近再生した項目", "recent");

    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let title = page_title("最近再生した項目");
    title.set_hexpand(true);
    top_row.append(&title);

    let play_btn = capsule_button("再生", Some("music-play-symbolic"), true);
    let shuffle_btn = capsule_button("シャッフル", Some("music-shuffle-symbolic"), false);
    top_row.append(&play_btn);
    top_row.append(&shuffle_btn);
    sc.content.append(&top_row);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    let list_box = gtk::ListBox::new();
    list_box.add_css_class("music-track-list");
    list_box.set_selection_mode(gtk::SelectionMode::Single);
    stack.add_named(&list_box, Some("list"));

    let (empty_box, _, _) = empty_state(
        "music-recent-symbolic",
        "最近再生した項目はありません",
        "曲を再生すると、ここに履歴が並びます。",
        None,
    );
    stack.add_named(&empty_box, Some("empty"));
    sc.content.append(&stack);

    let rows_state: Rc<RefCell<Vec<Rc<TrackRowHandle>>>> = Rc::new(RefCell::new(Vec::new()));
    let tracks_state: Rc<RefCell<Vec<Track>>> = Rc::new(RefCell::new(Vec::new()));

    let page_w = sc.page.downgrade();
    let rebuild = {
        let ctx = ctx.clone();
        let list_box = list_box.clone();
        let stack = stack.clone();
        let play_btn = play_btn.clone();
        let shuffle_btn = shuffle_btn.clone();
        let rows_state = Rc::clone(&rows_state);
        let tracks_state = Rc::clone(&tracks_state);
        move || {
            if page_w.upgrade().is_none() {
                return;
            }
            let hist = ctx.store().history();
            while let Some(c) = list_box.first_child() {
                list_box.remove(&c);
            }
            rows_state.borrow_mut().clear();
            *tracks_state.borrow_mut() = hist.clone();

            let has = !hist.is_empty();
            play_btn.set_sensitive(has);
            shuffle_btn.set_sensitive(has);
            stack.set_visible_child_name(if has { "list" } else { "empty" });

            let cur_key = track_key(ctx.store().current_track().as_ref());
            let playing = ctx.store().status().state == "playing";
            let artwork = ctx.artwork();

            for (i, tr) in hist.iter().enumerate() {
                let c = ctx.clone();
                let t = tr.clone();
                let rh = TrackRowHandle::new(
                    &artwork,
                    tr.clone(),
                    "list",
                    Some(i + 1),
                    Some(i),
                    true,
                    None,
                    Rc::new(move || Some(c.track_menu(t.clone(), None, ""))),
                );
                let is_cur = !cur_key.is_empty() && track_key(Some(tr)) == cur_key;
                rh.set_current(is_cur, playing);
                list_box.append(&rh.row);
                rows_state.borrow_mut().push(rh);
            }
        }
    };

    {
        let ctx_c = ctx.clone();
        let trs = Rc::clone(&tracks_state);
        list_box.connect_row_activated(move |_, row| {
            let list = trs.borrow().clone();
            let idx = row.index().max(0) as usize;
            if idx < list.len() {
                ctx_c.play_tracks(
                    &list,
                    idx,
                    Some(Source {
                        provider: "history".to_string(),
                        id: "recent".to_string(),
                        name: "最近再生した項目".to_string(),
                    }),
                );
            }
        });
    }
    {
        let ctx_c = ctx.clone();
        let trs = Rc::clone(&tracks_state);
        play_btn.connect_clicked(move |_| {
            let list = trs.borrow().clone();
            if !list.is_empty() {
                ctx_c.store().set_shuffle(false);
                ctx_c.play_tracks(&list, 0, None);
            }
        });
    }
    {
        let ctx_c = ctx.clone();
        let trs = Rc::clone(&tracks_state);
        shuffle_btn.connect_clicked(move |_| {
            let list = trs.borrow().clone();
            if !list.is_empty() {
                ctx_c.store().set_shuffle(true);
                ctx_c.play_tracks(&list, 0, None);
            }
        });
    }

    let r1 = rebuild.clone();
    ctx.store().connect_history_changed(move || r1());
    let r2 = rebuild.clone();
    ctx.store().connect_track_changed(move || r2());
    let r3 = rebuild.clone();
    ctx.store().connect_state_changed(move || r3());

    rebuild();
    ctx.store().refresh_history();
    sc.page
}
