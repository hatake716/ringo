//! 再生中のリストページ。

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;

use crate::context::AppContext;
use crate::pages::PageScaffold;
use crate::widgets::{
    capsule_button, empty_state, format_count, format_total_duration, make_label, page_title,
    TrackRowHandle,
};

pub fn build(ctx: &AppContext) -> adw::NavigationPage {
    let sc = PageScaffold::new("再生中のリスト", "nowplaying");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    texts.set_hexpand(true);
    let title = page_title("再生中のリスト");
    let meta = make_label("", &["music-page-subtitle"], 0.0, true);
    texts.append(&title);
    texts.append(&meta);
    top.append(&texts);

    let save_btn = capsule_button("プレイリストとして保存", None, false);
    top.append(&save_btn);
    sc.content.append(&top);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    let list_box = gtk::ListBox::new();
    list_box.add_css_class("music-track-list");
    list_box.set_selection_mode(gtk::SelectionMode::Single);
    stack.add_named(&list_box, Some("list"));

    let (empty_box, _, _) = empty_state(
        "music-note-list-symbolic",
        "再生中のリストは空です",
        "プレイリストや検索から曲を選んで再生してください。",
        None,
    );
    stack.add_named(&empty_box, Some("empty"));
    sc.content.append(&stack);

    let rows_state: Rc<RefCell<Vec<Rc<TrackRowHandle>>>> = Rc::new(RefCell::new(Vec::new()));

    let page_w = sc.page.downgrade();
    let rebuild = {
        let ctx = ctx.clone();
        let list_box = list_box.clone();
        let stack = stack.clone();
        let title = title.clone();
        let meta = meta.clone();
        let save_btn = save_btn.clone();
        let rows_state = Rc::clone(&rows_state);
        move || {
            if page_w.upgrade().is_none() {
                return;
            }
            let store = ctx.store();
            let pl = store.playlist();
            let st = store.status();
            let heading = if !pl.source.name.is_empty() {
                pl.source.name.clone()
            } else {
                "再生中のリスト".to_string()
            };
            title.set_text(&heading);

            let total_secs: f64 = pl.tracks.iter().map(|t| t.duration as f64).sum();
            let dur = format_total_duration(total_secs);
            let mut parts = vec![format_count(pl.tracks.len())];
            if !dur.is_empty() {
                parts.push(dur);
            }
            meta.set_text(&parts.join(" · "));

            while let Some(c) = list_box.first_child() {
                list_box.remove(&c);
            }
            rows_state.borrow_mut().clear();

            let has = !pl.tracks.is_empty();
            save_btn.set_sensitive(
                has && store.connected()
                    && store.supports("playlist_add")
                    && pl.tracks.iter().any(|t| !t.live && !t.unplayable),
            );
            stack.set_visible_child_name(if has { "list" } else { "empty" });

            let playing = st.state == "playing";
            let artwork = ctx.artwork();
            for (i, tr) in pl.tracks.iter().enumerate() {
                let c = ctx.clone();
                let t = tr.clone();
                let rh = TrackRowHandle::new(
                    &artwork,
                    tr.clone(),
                    "album",
                    Some(i + 1),
                    Some(i),
                    true,
                    None,
                    Rc::new(move || Some(c.track_menu(t.clone(), Some(i), "nowplaying"))),
                );
                rh.set_current(i as i64 == pl.index, playing);
                list_box.append(&rh.row);
                rows_state.borrow_mut().push(rh);
            }
        }
    };

    {
        let ctx_c = ctx.clone();
        list_box.connect_row_activated(move |_, row| {
            let idx = row.index().max(0) as usize;
            let pl = ctx_c.store().playlist();
            if let Some(tr) = pl.track_at(idx) {
                ctx_c.store().play_index(idx, Some(&tr.path), None);
            }
        });
    }
    {
        let ctx_c = ctx.clone();
        save_btn.connect_clicked(move |_| {
            let tracks: Vec<_> = ctx_c
                .store()
                .playlist()
                .tracks
                .into_iter()
                .filter(|t| !t.live && !t.unplayable)
                .collect();
            if !tracks.is_empty() {
                ctx_c.ask_new_playlist(tracks);
            }
        });
    }

    let r1 = rebuild.clone();
    ctx.store().connect_playlist_changed(move || r1());
    let r2 = rebuild.clone();
    ctx.store().connect_state_changed(move || r2());
    let r3 = rebuild.clone();
    ctx.store().connect_track_changed(move || r3());

    rebuild();
    sc.page
}
