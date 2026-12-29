//! 検索ページ (Spotify / YouTube / ライブラリ、曲 + プレイリスト検索、カテゴリー、トップチャート)。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use crate::artwork::ArtSubject;
use crate::context::{AppContext, NavParams};
use crate::pages::PageScaffold;
use crate::protocol::{track_key, PlaylistInfo, Source, Track};
use crate::widgets::{
    capsule_button, category_tile, chip_button, empty_state, loading_state, make_label,
    make_wrapped_label, media_card, page_title, section_header, shelf, Artwork, TrackRowHandle,
};

const SCOPES: &[(&str, &str)] = &[
    ("spotify", "Spotify"),
    ("youtube", "YouTube"),
    ("library", "ライブラリ"),
];

const CATEGORIES: &[(&str, &str)] = &[
    ("J-Pop", "J-Pop"),
    ("アニメ", "アニメ"),
    ("ロック", "ロック"),
    ("ジャズ", "ジャズ"),
    ("クラシック", "クラシック"),
    ("チルアウト", "chill"),
    ("ヒップホップ", "hip hop"),
    ("サウンドトラック", "soundtrack"),
];

pub fn build(ctx: &AppContext, initial_query: &str) -> adw::NavigationPage {
    let sc = PageScaffold::new("検索", "search");

    let title = page_title("検索");
    sc.content.append(&title);

    // 検索バー + 範囲切替
    let bar_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let entry = gtk::SearchEntry::new();
    entry.add_css_class("search");
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("アーティスト、曲、プレイリスト"));
    bar_row.append(&entry);

    let scope_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    scope_box.add_css_class("linked");
    scope_box.add_css_class("music-scope-bar");
    let current_scope = Rc::new(RefCell::new(ctx.state().borrow().search_scope.clone()));
    if !SCOPES.iter().any(|(k, _)| *k == current_scope.borrow().as_str()) {
        *current_scope.borrow_mut() = "spotify".to_string();
    }
    let mut scope_buttons: Vec<(String, gtk::ToggleButton)> = Vec::new();
    let mut group_first: Option<gtk::ToggleButton> = None;
    for &(key, label) in SCOPES {
        let btn = gtk::ToggleButton::with_label(label);
        btn.add_css_class("music-scope-button");
        if let Some(ref first) = group_first {
            btn.set_group(Some(first));
        } else {
            group_first = Some(btn.clone());
        }
        if key == current_scope.borrow().as_str() {
            btn.set_active(true);
        }
        scope_box.append(&btn);
        scope_buttons.push((key.to_string(), btn));
    }
    bar_row.append(&scope_box);
    sc.content.append(&bar_row);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    sc.content.append(&stack);

    let browse_box = gtk::Box::new(gtk::Orientation::Vertical, 22);
    stack.add_named(&browse_box, Some("browse"));

    let loading_box = loading_state("検索しています…");
    stack.add_named(&loading_box, Some("loading"));

    let results_box = gtk::Box::new(gtk::Orientation::Vertical, 20);
    stack.add_named(&results_box, Some("results"));
    stack.set_visible_child_name("browse");

    let search_token = Rc::new(RefCell::new(0u64));
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let rows_holder: Rc<RefCell<Vec<Rc<TrackRowHandle>>>> = Rc::new(RefCell::new(Vec::new()));

    // 検索実行関数
    let run_search: Rc<dyn Fn(String, bool)> = {
        let ctx = ctx.clone();
        let stack = stack.clone();
        let results_box = results_box.clone();
        let current_scope = Rc::clone(&current_scope);
        let search_token = Rc::clone(&search_token);
        let rows_holder = Rc::clone(&rows_holder);
        Rc::new(move |query: String, record_history: bool| {
            let q = query.trim().to_string();
            if q.is_empty() {
                stack.set_visible_child_name("browse");
                return;
            }
            if record_history {
                ctx.state().borrow_mut().add_recent_search(&q);
            }
            let tok = {
                let mut t = search_token.borrow_mut();
                *t += 1;
                *t
            };
            let scope = current_scope.borrow().clone();
            stack.set_visible_child_name("loading");

            let tracks_res: Rc<RefCell<Option<Result<Vec<Track>, String>>>> =
                Rc::new(RefCell::new(None));
            let playlists_res: Rc<RefCell<Option<Vec<PlaylistInfo>>>> =
                Rc::new(RefCell::new(if scope == "library" { Some(Vec::new()) } else { None }));

            let render = {
                let ctx = ctx.clone();
                let stack = stack.clone();
                let results_box = results_box.clone();
                let search_token = Rc::clone(&search_token);
                let tracks_res = Rc::clone(&tracks_res);
                let playlists_res = Rc::clone(&playlists_res);
                let rows_holder = Rc::clone(&rows_holder);
                let q_owned = q.clone();
                let scope_owned = scope.clone();
                Rc::new(move || {
                    if *search_token.borrow() != tok {
                        return;
                    }
                    let tr_opt = tracks_res.borrow().clone();
                    let pl_opt = playlists_res.borrow().clone();
                    let Some(tr_res) = tr_opt else { return };
                    let Some(pl_list) = pl_opt else { return };

                    while let Some(c) = results_box.first_child() {
                        results_box.remove(&c);
                    }
                    rows_holder.borrow_mut().clear();

                    let (tracks, track_err) = match tr_res {
                        Ok(tracks) => (tracks, None),
                        Err(err) => (Vec::new(), Some(err)),
                    };

                    if tracks.is_empty() && pl_list.is_empty() {
                        if let Some(err) = track_err {
                            let low = err.to_lowercase();
                            let need_spotify_setup = scope_owned == "spotify"
                                && (low.contains("未連携")
                                    || low.contains("サインイン")
                                    || low.contains("ログイン")
                                    || low.contains("認証")
                                    || low.contains("needs_auth")
                                    || low.contains("unauthorized"));
                            let (e, _, btn) = empty_state(
                                "music-search-symbolic",
                                "検索できませんでした",
                                &err,
                                if need_spotify_setup {
                                    Some("サービス連携で Spotify を設定")
                                } else {
                                    None
                                },
                            );
                            if let Some(b) = btn {
                                let c = ctx.clone();
                                b.connect_clicked(move |_| c.open_settings("spotify"));
                            }
                            results_box.append(&e);
                        } else {
                            let (e, _, _) = empty_state(
                                "music-search-symbolic",
                                "見つかりませんでした",
                                &format!("「{q_owned}」に一致する曲やプレイリストがありません。"),
                                None,
                            );
                            results_box.append(&e);
                        }
                    } else {
                        if let Some(err) = track_err {
                            let note = make_wrapped_label(
                                &format!("曲の検索に失敗しました: {err}"),
                                &["music-page-note"],
                                0.0,
                                3,
                            );
                            results_box.append(&note);
                        }
                        let artwork = ctx.artwork();
                        // トップ結果
                        if let Some(top) = tracks.first() {
                            let (hdr, _) = section_header("トップ結果", None);
                            results_box.append(&hdr);
                            let card = gtk::Box::new(gtk::Orientation::Horizontal, 14);
                            card.add_css_class("music-top-result");
                            let art = Artwork::new(64, 64, 6.0, false, true);
                            let k = track_key(Some(top));
                            art.set_subject(&artwork, ArtSubject::Track(top.clone()), &k, "track");
                            card.append(&art);

                            let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
                            texts.set_valign(gtk::Align::Center);
                            texts.set_hexpand(true);
                            texts.append(&make_label(
                                &top.display_title(),
                                &["music-top-result-title"],
                                0.0,
                                true,
                            ));
                            texts.append(&make_label(
                                &top.subtitle(),
                                &["music-top-result-subtitle"],
                                0.0,
                                true,
                            ));
                            card.append(&texts);

                            let play_btn = capsule_button("再生", Some("music-play-symbolic"), true);
                            play_btn.add_css_class("music-top-result-play");
                            play_btn.set_valign(gtk::Align::Center);
                            {
                                let c = ctx.clone();
                                let all = tracks.clone();
                                let src_name = format!("検索「{q_owned}」");
                                let sp = scope_owned.clone();
                                play_btn.connect_clicked(move |_| {
                                    c.play_tracks(
                                        &all,
                                        0,
                                        Some(Source {
                                            provider: sp.clone(),
                                            id: src_name.clone(),
                                            name: src_name.clone(),
                                        }),
                                    );
                                });
                            }
                            card.append(&play_btn);
                            results_box.append(&card);
                        }

                        // 曲リスト
                        if !tracks.is_empty() {
                            let (hdr, _) = section_header("曲", None);
                            results_box.append(&hdr);
                            let lb = gtk::ListBox::new();
                            lb.add_css_class("music-track-list");
                            lb.set_selection_mode(gtk::SelectionMode::Single);
                            for (i, tr) in tracks.iter().enumerate() {
                                let c = ctx.clone();
                                let t = tr.clone();
                                let rh = TrackRowHandle::new(
                                    &artwork,
                                    tr.clone(),
                                    "list",
                                    Some(i + 1),
                                    Some(i),
                                    true,
                                    Some(""),
                                    Rc::new(move || Some(c.track_menu(t.clone(), None, ""))),
                                );
                                lb.append(&rh.row);
                                rows_holder.borrow_mut().push(rh);
                            }
                            let c_act = ctx.clone();
                            let all = tracks.clone();
                            let src_name = format!("検索「{q_owned}」");
                            let sp = scope_owned.clone();
                            lb.connect_row_activated(move |_, row| {
                                let idx = row.index().max(0) as usize;
                                if idx < all.len() {
                                    c_act.play_tracks(
                                        &all,
                                        idx,
                                        Some(Source {
                                            provider: sp.clone(),
                                            id: src_name.clone(),
                                            name: src_name.clone(),
                                        }),
                                    );
                                }
                            });
                            results_box.append(&lb);
                        }

                        // プレイリスト結果
                        if !pl_list.is_empty() {
                            let (hdr, _) = section_header("プレイリスト", None);
                            results_box.append(&hdr);
                            let mut cards: Vec<gtk::Widget> = Vec::new();
                            for info in &pl_list {
                                let k = format!("{}:{}", info.provider, info.id);
                                let subj = if !info.image.is_empty() {
                                    ArtSubject::Url(info.image.clone())
                                } else {
                                    ArtSubject::Placeholder {
                                        key: k.clone(),
                                        kind: "playlist".to_string(),
                                    }
                                };
                                let sub = if !info.owner.is_empty() {
                                    info.owner.clone()
                                } else if info.track_count > 0 {
                                    format!("{} 曲", info.track_count)
                                } else {
                                    ctx.provider_label(&info.provider)
                                };
                                let card = media_card(
                                    &artwork,
                                    subj,
                                    &k,
                                    "playlist",
                                    &info.name,
                                    &sub,
                                    156,
                                );
                                let c = ctx.clone();
                                let p = info.clone();
                                card.connect_clicked(move |_| {
                                    c.navigate(
                                        "playlist",
                                        NavParams {
                                            provider: p.provider.clone(),
                                            id: p.id.clone(),
                                            name: p.name.clone(),
                                            playlist_info: Some(p.clone()),
                                            ..Default::default()
                                        },
                                    );
                                });
                                cards.push(card.upcast());
                            }
                            results_box.append(&shelf(cards));
                        }
                    }
                    stack.set_visible_child_name("results");
                })
            };

            if scope == "library" {
                let tr_c = Rc::clone(&tracks_res);
                let ren = Rc::clone(&render);
                ctx.catalog().search_library(&q, 200, move |res| {
                    *tr_c.borrow_mut() = Some(res.map_err(|r| r.message()));
                    ren();
                });
            } else {
                let tr_c = Rc::clone(&tracks_res);
                let ren1 = Rc::clone(&render);
                ctx.catalog()
                    .search(&scope, &q, 25, false, Some("search"), move |res| {
                        if let Err(ref r) = res {
                            if r.kind == "cancelled" {
                                return;
                            }
                        }
                        *tr_c.borrow_mut() = Some(res.map_err(|r| r.message()));
                        ren1();
                    });

                let pl_c = Rc::clone(&playlists_res);
                let ren2 = Rc::clone(&render);
                ctx.catalog().search_playlists(
                    &scope,
                    &q,
                    10,
                    false,
                    Some("search-playlists"),
                    move |res| {
                        if let Err(ref r) = res {
                            if r.kind == "cancelled" {
                                return;
                            }
                        }
                        *pl_c.borrow_mut() = Some(res.unwrap_or_default());
                        ren2();
                    },
                );
            }
        })
    };

    // ブラウズ画面 (最近の検索 + カテゴリー + 日本トップ50)
    let rebuild_browse = {
        let ctx = ctx.clone();
        let browse_w = browse_box.downgrade();
        let entry_w = entry.downgrade();
        let run_search = Rc::clone(&run_search);
        move || {
            let (Some(browse_box), Some(entry)) = (browse_w.upgrade(), entry_w.upgrade()) else {
                return;
            };
            while let Some(c) = browse_box.first_child() {
                browse_box.remove(&c);
            }
            let recent = ctx.state().borrow().recent_searches.clone();
            if !recent.is_empty() {
                let (hdr, clear_btn) = section_header("最近の検索", Some("消去"));
                let chips = gtk::FlowBox::new();
                chips.add_css_class("music-chips");
                chips.set_selection_mode(gtk::SelectionMode::None);
                chips.set_column_spacing(8);
                chips.set_row_spacing(8);
                chips.set_min_children_per_line(1);
                chips.set_max_children_per_line(30);
                if let Some(b) = clear_btn {
                    let c = ctx.clone();
                    let hdr_c = hdr.clone();
                    let chips_c = chips.clone();
                    b.connect_clicked(move |_| {
                        c.state().borrow_mut().clear_recent_searches();
                        hdr_c.set_visible(false);
                        chips_c.set_visible(false);
                    });
                }
                browse_box.append(&hdr);
                for q in recent {
                    let ch = chip_button(&q);
                    let e = entry.clone();
                    let rs = Rc::clone(&run_search);
                    let q_c = q.clone();
                    ch.connect_clicked(move |_| {
                        e.set_text(&q_c);
                        rs(q_c.clone(), true);
                    });
                    chips.append(&ch);
                }
                browse_box.append(&chips);
            }

            // 日本トップ50
            let charts = ctx.charts();
            if charts.has_data() {
                let entries = charts.entries();
                let tracks = charts.tracks();
                let (hdr, _) = section_header("日本のトップ 50", None);
                browse_box.append(&hdr);
                let artwork = ctx.artwork();
                let mut cards: Vec<gtk::Widget> = Vec::new();
                for (i, ce) in entries.iter().enumerate() {
                    let k = track_key(Some(&ce.track));
                    let card = media_card(
                        &artwork,
                        ArtSubject::Track(ce.track.clone()),
                        &k,
                        "track",
                        &format!("{}. {}", ce.rank, ce.track.display_title()),
                        &ce.track.artist,
                        148,
                    );
                    let c = ctx.clone();
                    let all = tracks.clone();
                    card.connect_clicked(move |_| c.play_tracks(&all, i, None));
                    cards.push(card.upcast());
                }
                browse_box.append(&shelf(cards));
            }

            // カテゴリーを探す
            let (hdr, _) = section_header("カテゴリーを探す", None);
            browse_box.append(&hdr);
            let grid = gtk::FlowBox::new();
            grid.add_css_class("music-grid");
            grid.set_selection_mode(gtk::SelectionMode::None);
            grid.set_column_spacing(14);
            grid.set_row_spacing(14);
            grid.set_homogeneous(true);
            grid.set_min_children_per_line(2);
            grid.set_max_children_per_line(6);
            for &(title, query) in CATEGORIES {
                let tile = category_tile(title, query);
                let e = entry.clone();
                let rs = Rc::clone(&run_search);
                tile.connect_clicked(move |_| {
                    e.set_text(query);
                    rs(query.to_string(), true);
                });
                grid.append(&tile);
            }
            browse_box.append(&grid);
        }
    };

    // 入力・範囲切替イベント
    {
        let timer_c = Rc::clone(&timer);
        let rs = Rc::clone(&run_search);
        entry.connect_search_changed(move |e| {
            if let Some(id) = timer_c.borrow_mut().take() {
                id.remove();
            }
            let q = e.text().to_string();
            if q.trim().is_empty() {
                rs(String::new(), false);
                return;
            }
            let t2 = Rc::clone(&timer_c);
            let rs2 = Rc::clone(&rs);
            let id = glib::timeout_add_local_once(Duration::from_millis(320), move || {
                *t2.borrow_mut() = None;
                rs2(q, false);
            });
            *timer_c.borrow_mut() = Some(id);
        });
    }
    {
        let rs = Rc::clone(&run_search);
        entry.connect_activate(move |e| {
            rs(e.text().to_string(), true);
        });
    }
    for (key, btn) in scope_buttons {
        let cs = Rc::clone(&current_scope);
        let ctx_c = ctx.clone();
        let e = entry.clone();
        let rs = Rc::clone(&run_search);
        btn.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            *cs.borrow_mut() = key.clone();
            {
                let state_rc = ctx_c.state();
                let mut s = state_rc.borrow_mut();
                s.search_scope = key.clone();
                s.save();
            }
            let q = e.text().to_string();
            if !q.trim().is_empty() {
                rs(q, false);
            }
        });
    }

    let rb_c = rebuild_browse.clone();
    ctx.charts().connect_changed(move || rb_c());
    rebuild_browse();

    if !initial_query.is_empty() {
        entry.set_text(initial_query);
        run_search(initial_query.to_string(), true);
    }

    sc.page
}
