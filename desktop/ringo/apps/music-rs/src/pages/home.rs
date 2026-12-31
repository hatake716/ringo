//! ホームページ。

use std::collections::HashSet;

use gtk::prelude::*;

use crate::artwork::ArtSubject;
use crate::context::{AppContext, NavParams};
use crate::pages::PageScaffold;
use crate::protocol::{track_key, PlaylistInfo, Source};
use crate::widgets::{
    capsule_button, empty_state, loading_state, make_label, media_card, page_title,
    section_header, shelf, Artwork,
};

pub fn build(ctx: &AppContext) -> adw::NavigationPage {
    let sc = PageScaffold::new("ホーム", "home");
    sc.content.append(&page_title("ホーム"));

    let body = gtk::Box::new(gtk::Orientation::Vertical, 26);
    sc.content.append(&body);

    let rebuild = {
        let ctx = ctx.clone();
        let body_w = body.downgrade();
        move || {
            let Some(body) = body_w.upgrade() else {
                return;
            };
            while let Some(c) = body.first_child() {
                body.remove(&c);
            }
            let store = ctx.store();
            let artwork = ctx.artwork();

            // 1. 再生中カード (再生中/一時停止中の曲があれば)
            if let Some(tr) = store.current_track() {
                let card = gtk::Box::new(gtk::Orientation::Horizontal, 16);
                card.add_css_class("music-home-now");
                let art = Artwork::new(84, 84, 8.0, true, true);
                let key = track_key(Some(&tr));
                let kind = if tr.live { "station" } else { "track" };
                art.set_subject(&artwork, ArtSubject::Track(tr.clone()), &key, kind);
                card.append(&art);

                let texts = gtk::Box::new(gtk::Orientation::Vertical, 4);
                texts.set_valign(gtk::Align::Center);
                texts.set_hexpand(true);
                texts.append(&make_label("再生中", &["music-home-now-kicker"], 0.0, false));
                texts.append(&make_label(&tr.display_title(), &["music-home-now-title"], 0.0, true));
                let sub = tr.subtitle();
                if !sub.is_empty() {
                    texts.append(&make_label(&sub, &["music-home-now-subtitle"], 0.0, true));
                }
                card.append(&texts);

                let open_btn = capsule_button("再生中のリスト", None, false);
                open_btn.set_valign(gtk::Align::Center);
                {
                    let c = ctx.clone();
                    open_btn.connect_clicked(move |_| c.navigate("nowplaying", NavParams::default()));
                }
                card.append(&open_btn);
                body.append(&card);
            }

            // 2. 最近再生した項目
            let hist = store.history();
            if !hist.is_empty() {
                let sec = gtk::Box::new(gtk::Orientation::Vertical, 10);
                let (hdr, more_btn) = section_header("最近再生した項目", Some("すべて表示"));
                if let Some(b) = more_btn {
                    let c = ctx.clone();
                    b.connect_clicked(move |_| c.navigate("recent", NavParams::default()));
                }
                sec.append(&hdr);

                let mut seen = HashSet::new();
                let mut cards: Vec<gtk::Widget> = Vec::new();
                for (i, tr) in hist.iter().enumerate() {
                    let k = track_key(Some(tr));
                    if !seen.insert(k.clone()) {
                        continue;
                    }
                    let kind = if tr.live { "station" } else { "track" };
                    let card = media_card(
                        &artwork,
                        ArtSubject::Track(tr.clone()),
                        &k,
                        kind,
                        &tr.display_title(),
                        &tr.artist,
                        156,
                    );
                    let c = ctx.clone();
                    let list = hist.clone();
                    card.connect_clicked(move |_| {
                        c.play_tracks(
                            &list,
                            i,
                            Some(Source {
                                provider: "history".to_string(),
                                id: "recent".to_string(),
                                name: "最近再生した項目".to_string(),
                            }),
                        );
                    });
                    cards.push(card.upcast());
                    if cards.len() >= 14 {
                        break;
                    }
                }
                sec.append(&shelf(cards));
                body.append(&sec);
            }

            // 3. 日本トップ50チャート
            let charts = ctx.charts();
            if charts.has_data() {
                let entries = charts.entries();
                let tracks = charts.tracks();
                let sec = gtk::Box::new(gtk::Orientation::Vertical, 10);
                let (hdr, _) = section_header("日本のトップ 50", None);
                sec.append(&hdr);

                let mut cards: Vec<gtk::Widget> = Vec::new();
                for (i, entry) in entries.iter().enumerate() {
                    let k = track_key(Some(&entry.track));
                    let title = format!("{}. {}", entry.rank, entry.track.display_title());
                    let card = media_card(
                        &artwork,
                        ArtSubject::Track(entry.track.clone()),
                        &k,
                        "track",
                        &title,
                        &entry.track.artist,
                        156,
                    );
                    let c = ctx.clone();
                    let all = tracks.clone();
                    card.connect_clicked(move |_| {
                        c.play_tracks(
                            &all,
                            i,
                            Some(Source {
                                provider: "charts".to_string(),
                                id: "top50-jp".to_string(),
                                name: "日本のトップ 50".to_string(),
                            }),
                        );
                    });
                    cards.push(card.upcast());
                }
                sec.append(&shelf(cards));
                body.append(&sec);
            }

            // 4. この PC のプレイリスト
            let local = ctx.local_playlists();
            if !local.is_empty() {
                let sec = gtk::Box::new(gtk::Orientation::Vertical, 10);
                let (hdr, more_btn) = section_header("プレイリスト", Some("すべて表示"));
                if let Some(b) = more_btn {
                    let c = ctx.clone();
                    b.connect_clicked(move |_| c.navigate("playlists", NavParams::default()));
                }
                sec.append(&hdr);

                let mut cards: Vec<gtk::Widget> = Vec::new();
                for name in local.iter().take(12) {
                    let rec = ctx.import_record(name);
                    let subj = rec
                        .as_ref()
                        .filter(|r| !r.cover_url.is_empty())
                        .map(|r| ArtSubject::Url(r.cover_url.clone()))
                        .unwrap_or_else(|| ArtSubject::Placeholder {
                            key: format!("local:{name}"),
                            kind: "playlist".to_string(),
                        });
                    let sub = rec
                        .as_ref()
                        .map(|r| format!("Spotify · {} 曲", r.count))
                        .unwrap_or_else(|| "この PC".to_string());
                    let card = media_card(
                        &artwork,
                        subj,
                        &format!("local:{name}"),
                        "playlist",
                        name,
                        &sub,
                        156,
                    );
                    let c = ctx.clone();
                    let n = name.clone();
                    card.connect_clicked(move |_| {
                        c.navigate(
                            "playlist",
                            NavParams {
                                provider: "local".to_string(),
                                id: n.clone(),
                                name: n.clone(),
                                ..Default::default()
                            },
                        );
                    });
                    cards.push(card.upcast());
                }
                sec.append(&shelf(cards));
                body.append(&sec);
            }

            // 5. 保存済みプレイリスト
            let saved = ctx.saved_playlists();
            if !saved.is_empty() {
                let sec = gtk::Box::new(gtk::Orientation::Vertical, 10);
                let (hdr, _) = section_header("保存したプレイリスト", None);
                sec.append(&hdr);
                let cards = playlist_cards(&ctx, &saved);
                sec.append(&shelf(cards));
                body.append(&sec);
            }

            // 5.5 YouTube Music プレイリスト
            let yt_pls = ctx.youtube_playlists();
            if !yt_pls.is_empty() {
                let sec = gtk::Box::new(gtk::Orientation::Vertical, 10);
                let (hdr, _) = section_header("YouTube Music のプレイリスト", None);
                sec.append(&hdr);
                let cards = playlist_cards(&ctx, &yt_pls[..yt_pls.len().min(12)]);
                sec.append(&shelf(cards));
                body.append(&sec);
            }

            // 6. オンラインプロバイダーのプレイリスト (非同期取得)
            if store.connected() && store.supports("providers") {
                let prov_box = gtk::Box::new(gtk::Orientation::Vertical, 22);
                body.append(&prov_box);
                let c = ctx.clone();
                let pb_box = prov_box.clone();
                ctx.catalog().providers(false, move |res| {
                    let Ok(provs) = res else { return };
                    for p in provs {
                        if !p.playlists || p.key == "local" || p.key == "radio" {
                            continue;
                        }
                        let sec = gtk::Box::new(gtk::Orientation::Vertical, 10);
                        let label = if p.name.is_empty() {
                            p.key.clone()
                        } else {
                            p.name.clone()
                        };
                        let (hdr, _) = section_header(&format!("{label} のプレイリスト"), None);
                        sec.append(&hdr);
                        let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
                        holder.append(&loading_state(""));
                        sec.append(&holder);
                        pb_box.append(&sec);

                        let c2 = c.clone();
                        let sec_c = sec.clone();
                        let holder_c = holder.clone();
                        c.catalog().playlists(&p.key, false, move |pres| {
                            while let Some(ch) = holder_c.first_child() {
                                holder_c.remove(&ch);
                            }
                            match pres {
                                Ok(list) if !list.is_empty() => {
                                    let cards = playlist_cards(&c2, &list[..list.len().min(12)]);
                                    holder_c.append(&shelf(cards));
                                }
                                _ => {
                                    sec_c.set_visible(false);
                                }
                            }
                        });
                    }
                });
            }

            if body.first_child().is_none() {
                let (e, _, _) = empty_state(
                    "music-home-symbolic",
                    "ようこそ",
                    "検索やラジオから好きな音楽を再生しましょう。",
                    None,
                );
                body.append(&e);
            }
        }
    };

    let r1 = rebuild.clone();
    ctx.store().connect_history_changed(move || r1());
    let r2 = rebuild.clone();
    ctx.store().connect_track_changed(move || r2());
    let r3 = rebuild.clone();
    ctx.connect_local_playlists_changed(move || r3());
    let r4 = rebuild.clone();
    ctx.connect_saved_playlists_changed(move || r4());
    let r5 = rebuild.clone();
    ctx.charts().connect_changed(move || r5());
    let r6 = rebuild.clone();
    ctx.connect_youtube_playlists_changed(move || r6());
    let r7 = rebuild.clone();
    ctx.connect_account_playlists_changed(move |_| r7());

    rebuild();
    sc.page
}

fn playlist_cards(ctx: &AppContext, list: &[PlaylistInfo]) -> Vec<gtk::Widget> {
    let artwork = ctx.artwork();
    let mut cards = Vec::new();
    for info in list {
        let key = format!("{}:{}", info.provider, info.id);
        let subj = if !info.image.is_empty() {
            ArtSubject::Url(info.image.clone())
        } else {
            ArtSubject::Placeholder {
                key: key.clone(),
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
        let card = media_card(&artwork, subj, &key, "playlist", &info.name, &sub, 156);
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
    cards
}
