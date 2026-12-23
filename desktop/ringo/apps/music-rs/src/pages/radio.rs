//! ラジオページ (Radio Browser API で日本の局・世界の人気局・局名検索)。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use crate::artwork::ArtSubject;
use crate::context::AppContext;
use crate::pages::PageScaffold;
use crate::protocol::{track_key, Source, Track};
use crate::radio::station_subtitle;
use crate::widgets::{empty_state, loading_state, media_card, page_title, section_header, shelf};

pub fn build(ctx: &AppContext) -> adw::NavigationPage {
    let sc = PageScaffold::new("ラジオ", "radio");

    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let title = page_title("ラジオ");
    title.set_hexpand(true);
    top_row.append(&title);

    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("放送局を検索"));
    search.set_size_request(240, -1);
    top_row.append(&search);
    sc.content.append(&top_row);

    let body_stack = gtk::Stack::new();
    body_stack.set_vexpand(true);
    sc.content.append(&body_stack);

    let browse_box = gtk::Box::new(gtk::Orientation::Vertical, 22);
    body_stack.add_named(&browse_box, Some("browse"));

    let results_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body_stack.add_named(&results_box, Some("results"));
    body_stack.set_visible_child_name("browse");

    let jp_container = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let (jp_hdr, _) = section_header("日本のラジオ局", None);
    jp_container.append(&jp_hdr);
    let jp_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    jp_body.append(&loading_state("日本のラジオ局を読み込んでいます…"));
    jp_container.append(&jp_body);
    browse_box.append(&jp_container);

    let top_container = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let (top_hdr, _) = section_header("世界の人気局", None);
    top_container.append(&top_hdr);
    let top_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    top_body.append(&loading_state("世界の人気局を読み込んでいます…"));
    top_container.append(&top_body);
    browse_box.append(&top_container);

    let render_stations = |ctx: &AppContext, target: &gtk::Box, stations: Vec<Track>, sec_name: &str| {
        while let Some(c) = target.first_child() {
            target.remove(&c);
        }
        if stations.is_empty() {
            let (e, _, _) = empty_state("music-radio-symbolic", "放送局が見つかりません", "", None);
            target.append(&e);
            return;
        }
        let artwork = ctx.artwork();
        let mut cards: Vec<gtk::Widget> = Vec::new();
        for (i, st) in stations.iter().enumerate() {
            let key = track_key(Some(st));
            let card = media_card(
                &artwork,
                ArtSubject::Track(st.clone()),
                &key,
                "station",
                &st.display_title(),
                &station_subtitle(st),
                148,
            );
            let c = ctx.clone();
            let list = stations.clone();
            let sname = sec_name.to_string();
            card.connect_clicked(move |_| {
                c.play_tracks(
                    &list,
                    i,
                    Some(Source {
                        provider: "radio".to_string(),
                        id: sname.clone(),
                        name: sname.clone(),
                    }),
                );
            });
            cards.push(card.upcast());
        }
        target.append(&shelf(cards));
    };

    {
        let ctx_c = ctx.clone();
        let jp_b = jp_body.clone();
        ctx.radio().by_country("JP", 40, move |res| match res {
            Ok(list) => render_stations(&ctx_c, &jp_b, list, "日本のラジオ局"),
            Err(err) => {
                while let Some(c) = jp_b.first_child() {
                    jp_b.remove(&c);
                }
                let (e, _, _) = empty_state("music-radio-symbolic", "読み込めませんでした", &err, None);
                jp_b.append(&e);
            }
        });
    }
    {
        let ctx_c = ctx.clone();
        let top_b = top_body.clone();
        ctx.radio().top(40, move |res| match res {
            Ok(list) => render_stations(&ctx_c, &top_b, list, "世界の人気局"),
            Err(err) => {
                while let Some(c) = top_b.first_child() {
                    top_b.remove(&c);
                }
                let (e, _, _) = empty_state("music-radio-symbolic", "読み込めませんでした", &err, None);
                top_b.append(&e);
            }
        });
    }

    // 検索
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let ctx_s = ctx.clone();
    let body_stack_c = body_stack.clone();
    let results_box_c = results_box.clone();
    search.connect_search_changed(move |entry| {
        if let Some(id) = timer.borrow_mut().take() {
            id.remove();
        }
        let q = entry.text().trim().to_string();
        if q.is_empty() {
            body_stack_c.set_visible_child_name("browse");
            return;
        }
        body_stack_c.set_visible_child_name("results");
        while let Some(c) = results_box_c.first_child() {
            results_box_c.remove(&c);
        }
        results_box_c.append(&loading_state("放送局を検索しています…"));

        let timer_c = Rc::clone(&timer);
        let ctx2 = ctx_s.clone();
        let rb = results_box_c.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(320), move || {
            *timer_c.borrow_mut() = None;
            let ctx3 = ctx2.clone();
            let rb2 = rb.clone();
            ctx2.radio().search(&q, 60, move |res| {
                while let Some(c) = rb2.first_child() {
                    rb2.remove(&c);
                }
                match res {
                    Ok(list) if !list.is_empty() => {
                        let flow = gtk::FlowBox::new();
                        flow.add_css_class("music-grid");
                        flow.set_selection_mode(gtk::SelectionMode::None);
                        flow.set_column_spacing(16);
                        flow.set_row_spacing(18);
                        flow.set_homogeneous(true);
                        let artwork = ctx3.artwork();
                        for (i, st) in list.iter().enumerate() {
                            let key = track_key(Some(st));
                            let card = media_card(
                                &artwork,
                                ArtSubject::Track(st.clone()),
                                &key,
                                "station",
                                &st.display_title(),
                                &station_subtitle(st),
                                148,
                            );
                            let c = ctx3.clone();
                            let all = list.clone();
                            card.connect_clicked(move |_| c.play_tracks(&all, i, None));
                            flow.append(&card);
                        }
                        rb2.append(&flow);
                    }
                    Ok(_) => {
                        let (e, _, _) = empty_state("music-radio-symbolic", "見つかりませんでした", "", None);
                        rb2.append(&e);
                    }
                    Err(err) => {
                        let (e, _, _) = empty_state("music-radio-symbolic", "検索できませんでした", &err, None);
                        rb2.append(&e);
                    }
                }
            });
        });
        *timer.borrow_mut() = Some(id);
    });

    sc.page
}
