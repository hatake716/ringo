//! すべてのプレイリスト一覧ページ & プレイリスト詳細ページ (Spotify 自動同期・公開ページフォールバック対応)。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;

use crate::artwork::ArtSubject;
use crate::context::{AppContext, NavParams};
use crate::importer::fetch_async;
use crate::pages::PageScaffold;
use crate::protocol::{
    is_spotify_not_accessible, is_spotify_owner_premium_required, public_playlist_key, track_key,
    PlaylistInfo, Source, Track, RECENTLY_PLAYED, SPOTIFY_OWNER_PREMIUM,
};
use crate::spotify_import::{
    parse_spotify_url, ImportRecord, SpotifyRef, EMBED_TRACK_CAP,
};
use crate::widgets::{
    capsule_button, empty_state, format_count, format_total_duration, loading_state, make_label,
    make_wrapped_label, media_card, page_title, section_header, Artwork, TrackRowHandle,
};
use crate::youtube_account;

fn imported_note(record: &ImportRecord) -> String {
    let base = if record.truncated && record.total > record.count {
        format!(
            "Spotify から取り込み (全 {} 曲のうち最初の {} 曲) · Spotify で再生します",
            record.total, record.count
        )
    } else {
        "Spotify から取り込み · Spotify で再生します".to_string()
    };
    if record.auto_sync {
        format!("{base} · 自動同期 ON")
    } else {
        base
    }
}

fn spotify_ref_for(provider: &str, pid: &str) -> Option<SpotifyRef> {
    if provider != "spotify" || pid.is_empty() {
        return None;
    }
    if pid.starts_with("spotify:") || pid.starts_with("http://") || pid.starts_with("https://") {
        return parse_spotify_url(pid).ok();
    }
    if pid.len() == 22 && pid.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Some(SpotifyRef::new("playlist", pid));
    }
    None
}

pub fn build_all(ctx: &AppContext) -> adw::NavigationPage {
    let sc = PageScaffold::new("すべてのプレイリスト", "playlists");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let title = page_title("すべてのプレイリスト");
    title.set_hexpand(true);
    top.append(&title);

    let sync_btn = capsule_button("すべて同期", Some("music-sync-symbolic"), false);
    {
        let c = ctx.clone();
        sync_btn.connect_clicked(move |_| {
            c.trigger_sync_all_with_toast();
        });
    }
    top.append(&sync_btn);

    let import_btn = capsule_button("Spotify から取り込む…", Some("music-import-symbolic"), false);
    {
        let c = ctx.clone();
        import_btn.connect_clicked(move |_| c.open_spotify_import(""));
    }
    top.append(&import_btn);

    let settings_btn = capsule_button("サービス連携", Some("music-settings-symbolic"), false);
    {
        let c = ctx.clone();
        settings_btn.connect_clicked(move |_| c.open_settings(""));
    }
    top.append(&settings_btn);
    sc.content.append(&top);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 22);
    sc.content.append(&body);

    let rebuild = {
        let ctx = ctx.clone();
        let body_w = body.downgrade();
        let sync_w = sync_btn.downgrade();
        let imp_w = import_btn.downgrade();
        move || {
            let Some(body) = body_w.upgrade() else {
                return;
            };
            if let Some(sb) = sync_w.upgrade() {
                sb.set_sensitive(ctx.store().connected());
            }
            if let Some(ib) = imp_w.upgrade() {
                ib.set_sensitive(ctx.store().connected() && ctx.store().supports("playlist_add"));
            }
            while let Some(c) = body.first_child() {
                body.remove(&c);
            }
            let artwork = ctx.artwork();

            // この PC
            let local = ctx.local_playlists();
            if !local.is_empty() {
                let (hdr, _) = section_header("この PC", None);
                body.append(&hdr);
                let flow = make_grid();
                for name in local {
                    let rec = ctx.import_record(&name);
                    let subj = rec
                        .as_ref()
                        .filter(|r| !r.cover_url.is_empty())
                        .map(|r| ArtSubject::Url(r.cover_url.clone()))
                        .unwrap_or_else(|| ArtSubject::Placeholder {
                            key: format!("local:{name}"),
                            kind: "playlist".to_string(),
                        });
                    let sub = match rec {
                        Some(r) if r.auto_sync => format!("Spotify · {} 曲 · 自動同期", r.count),
                        Some(r) => format!("Spotify · {} 曲", r.count),
                        None => "この PC".to_string(),
                    };
                    let card = media_card(
                        &artwork,
                        subj,
                        &format!("local:{name}"),
                        "playlist",
                        &name,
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
                    flow.append(&card);
                }
                body.append(&flow);
            }

            // 保存済み
            let saved = ctx.saved_playlists();
            if !saved.is_empty() {
                let (hdr, _) = section_header("保存したプレイリスト", None);
                body.append(&hdr);
                let flow = make_grid();
                for info in saved {
                    flow.append(&build_playlist_card(&ctx, &info));
                }
                body.append(&flow);
            }

            // YouTube Music (Google アカウント連携)
            let yt_pls: Vec<_> = ctx
                .youtube_playlists()
                .into_iter()
                .filter(|i| i.id != RECENTLY_PLAYED)
                .collect();
            if !yt_pls.is_empty() {
                let (hdr, _) = section_header("YouTube Music", None);
                body.append(&hdr);
                let flow = make_grid();
                for info in yt_pls {
                    flow.append(&build_playlist_card(&ctx, &info));
                }
                body.append(&flow);
            }

            // プロバイダー別
            if ctx.store().connected() && ctx.store().supports("providers") {
                let c = ctx.clone();
                let b_w = body.downgrade();
                ctx.catalog().providers(false, move |res| {
                    let Some(b) = b_w.upgrade() else { return };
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
                        let (hdr, _) = section_header(&label, None);
                        sec.append(&hdr);
                        let holder = gtk::Box::new(gtk::Orientation::Vertical, 8);
                        holder.append(&loading_state(""));
                        sec.append(&holder);
                        b.append(&sec);

                        let c2 = c.clone();
                        let pkey = p.key.clone();
                        let sec_w = sec.downgrade();
                        let holder_w = holder.downgrade();
                        c.catalog().playlists(&p.key, false, move |pres| {
                            let (Some(sec_c), Some(holder_c)) =
                                (sec_w.upgrade(), holder_w.upgrade())
                            else {
                                return;
                            };
                            while let Some(ch) = holder_c.first_child() {
                                holder_c.remove(&ch);
                            }
                            match pres {
                                Ok(list) => {
                                    let list: Vec<_> = list
                                        .into_iter()
                                        .filter(|i| i.id != RECENTLY_PLAYED)
                                        .collect();
                                    if list.is_empty() {
                                        sec_c.set_visible(false);
                                    } else {
                                        let flow = make_grid();
                                        for info in list {
                                            flow.append(&build_playlist_card(&c2, &info));
                                        }
                                        holder_c.append(&flow);
                                    }
                                }
                                Err(resp) => {
                                    if pkey == "spotify"
                                        && is_spotify_owner_premium_required(&resp.error)
                                    {
                                        let note = make_wrapped_label(
                                            SPOTIFY_OWNER_PREMIUM,
                                            &["music-page-note"],
                                            0.0,
                                            3,
                                        );
                                        holder_c.append(&note);
                                    } else {
                                        sec_c.set_visible(false);
                                    }
                                }
                            }
                        });
                    }
                });
            }
        }
    };

    let r1 = rebuild.clone();
    ctx.connect_local_playlists_changed(move || r1());
    let r2 = rebuild.clone();
    ctx.connect_saved_playlists_changed(move || r2());
    let r3 = rebuild.clone();
    ctx.connect_account_playlists_changed(move |_| r3());
    let r4 = rebuild.clone();
    ctx.store().connect_connection_changed(move || r4());
    let r5 = rebuild.clone();
    ctx.connect_youtube_playlists_changed(move || r5());

    rebuild();
    sc.page
}

pub fn build_detail(ctx: &AppContext, params: &NavParams) -> adw::NavigationPage {
    let provider = params.provider.clone();
    let pid = params.id.clone();
    let display_name = if params.name.is_empty() {
        pid.clone()
    } else {
        params.name.clone()
    };
    let editable = provider == "local" && pid != RECENTLY_PLAYED;
    let tag = format!("playlist:{provider}:{pid}");
    let sc = PageScaffold::new(&display_name, &tag);

    // ヘッダー (アートワーク + タイトル + 副題 + メタ + 注記 + 再生/シャッフル/保存/メニュー)
    let hero = gtk::Box::new(gtk::Orientation::Horizontal, 24);
    hero.add_css_class("music-playlist-hero");

    let art = Artwork::new(180, 180, 10.0, true, true);
    let art_key = format!("{provider}:{pid}");
    let rec = if editable {
        ctx.import_record(&pid)
    } else {
        None
    };
    let initial_img = params
        .playlist_info
        .as_ref()
        .map(|i| i.image.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| rec.as_ref().map(|r| r.cover_url.clone()).filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let has_initial_img = !initial_img.is_empty();
    let subj = if has_initial_img {
        ArtSubject::Url(initial_img)
    } else {
        ArtSubject::Placeholder {
            key: art_key.clone(),
            kind: "playlist".to_string(),
        }
    };
    art.set_subject(&ctx.artwork(), subj, &art_key, "playlist");
    hero.append(&art);

    let info_col = gtk::Box::new(gtk::Orientation::Vertical, 6);
    info_col.set_valign(gtk::Align::End);
    info_col.set_hexpand(true);
    let title_lbl = make_label(&display_name, &["music-playlist-title"], 0.0, true);
    let initial_sub = rec
        .as_ref()
        .map(|r| {
            if r.subtitle.is_empty() {
                "Spotify".to_string()
            } else {
                r.subtitle.clone()
            }
        })
        .unwrap_or_else(|| ctx.provider_label(&provider));
    let sub_lbl = make_label(&initial_sub, &["music-playlist-subtitle"], 0.0, true);
    let meta_lbl = make_label("", &["music-playlist-meta"], 0.0, true);
    let note_lbl = make_wrapped_label("", &["music-page-note"], 0.0, 2);
    if let Some(ref r) = rec {
        note_lbl.set_text(&imported_note(r));
        note_lbl.set_visible(true);
    } else {
        note_lbl.set_visible(false);
    }

    info_col.append(&title_lbl);
    info_col.append(&sub_lbl);
    info_col.append(&meta_lbl);
    info_col.append(&note_lbl);

    let actions_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    actions_row.set_margin_top(6);
    let play_btn = capsule_button("再生", Some("music-play-symbolic"), true);
    let shuffle_btn = capsule_button("シャッフル", Some("music-shuffle-symbolic"), false);
    play_btn.set_sensitive(false);
    shuffle_btn.set_sensitive(false);
    actions_row.append(&play_btn);
    actions_row.append(&shuffle_btn);

    // 公開プレイリスト保存/解除ボタン
    if public_playlist_key(&provider, &pid).is_some() {
        let is_saved = ctx.is_playlist_saved(&provider, &pid);
        let save_btn = capsule_button(
            if is_saved { "保存済み" } else { "ライブラリに保存" },
            None,
            false,
        );
        let c = ctx.clone();
        let pl_info = params.playlist_info.clone().unwrap_or(PlaylistInfo {
            provider: provider.clone(),
            id: pid.clone(),
            name: display_name.clone(),
            ..Default::default()
        });
        save_btn.connect_clicked(move |b| {
            let currently = c.is_playlist_saved(&pl_info.provider, &pl_info.id);
            if currently {
                if c.set_playlist_saved(pl_info.clone(), false) {
                    b.set_label("ライブラリに保存");
                }
            } else {
                c.save_playlist_to_account(pl_info.clone());
                b.set_label("保存済み");
            }
        });
        actions_row.append(&save_btn);
    }

    let more_btn = gtk::MenuButton::new();
    more_btn.set_icon_name("music-more-symbolic");
    more_btn.add_css_class("music-circle");
    more_btn.add_css_class("flat");
    more_btn.set_size_request(34, 34);
    more_btn.set_valign(gtk::Align::Center);
    more_btn.set_tooltip_text(Some("その他の操作"));
    actions_row.append(&more_btn);

    info_col.append(&actions_row);
    hero.append(&info_col);
    sc.content.append(&hero);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    let loading = loading_state("曲を読み込んでいます…");
    stack.add_named(&loading, Some("loading"));
    let list_box = gtk::ListBox::new();
    list_box.add_css_class("music-track-list");
    list_box.set_selection_mode(gtk::SelectionMode::Single);
    stack.add_named(&list_box, Some("list"));
    let (empty_box, empty_desc, empty_btn) = empty_state(
        "music-note-symbolic",
        "曲がありません",
        "",
        Some("Spotify から取り込む…"),
    );
    if let Some(ref b) = empty_btn {
        b.set_visible(false);
    }
    stack.add_named(&empty_box, Some("empty"));
    stack.set_visible_child_name("loading");
    sc.content.append(&stack);

    let tracks_state: Rc<RefCell<Vec<Track>>> = Rc::new(RefCell::new(Vec::new()));
    let rows_state: Rc<RefCell<Vec<Rc<TrackRowHandle>>>> = Rc::new(RefCell::new(Vec::new()));
    let serial = Rc::new(Cell::new(0u64));

    // メニュー構築 (その他の操作: キュー追加 / Spotify 更新・自動同期・開く / 削除)
    {
        let ctx_m = ctx.clone();
        let trs_m = Rc::clone(&tracks_state);
        let prov_m = provider.clone();
        let pid_m = pid.clone();
        let dname_m = display_name.clone();
        let note_w = note_lbl.downgrade();
        let hero_w = hero.downgrade();

        more_btn.set_create_popup_func(move |btn| {
            let Some(hero_ref) = hero_w.upgrade() else {
                return;
            };
            let menu = gio::Menu::new();
            let group = gio::SimpleActionGroup::new();
            let store = ctx_m.store();
            let tracks_now = trs_m.borrow().clone();
            let playable: Vec<Track> = tracks_now
                .iter()
                .filter(|t| !t.unplayable && !t.live)
                .cloned()
                .collect();

            // プレイリストへ追加 & キュー操作
            let q_sec = gio::Menu::new();
            q_sec.append(Some("プレイリストに追加…"), Some("page.add-to-playlist"));
            q_sec.append(Some("次に再生"), Some("page.play-next"));
            q_sec.append(Some("最後に再生"), Some("page.play-last"));
            menu.append_section(None, &q_sec);

            let add_act = gio::SimpleAction::new("add-to-playlist", None);
            add_act.set_enabled(!playable.is_empty() && store.connected());
            {
                let c = ctx_m.clone();
                let pl = playable.clone();
                add_act.connect_activate(move |_, _| c.choose_playlist(pl.clone()));
            }
            group.add_action(&add_act);

            for (aname, mode) in [("play-next", "next"), ("play-last", "end")] {
                let act = gio::SimpleAction::new(aname, None);
                act.set_enabled(!playable.is_empty() && store.supports("enqueue"));
                let c = ctx_m.clone();
                let pl = playable.clone();
                let dn = dname_m.clone();
                act.connect_activate(move |_, _| {
                    let c2 = c.clone();
                    let dn2 = dn.clone();
                    c.store().enqueue(
                        &pl,
                        mode,
                        Some(Box::new(move |r| {
                            if r.ok {
                                let pos = if mode == "next" { "次に" } else { "最後に" };
                                c2.toast(&format!("「{dn2}」を{pos}再生します"));
                            } else {
                                c2.toast(&format!("追加できませんでした: {}", r.message()));
                            }
                        })),
                    );
                });
                group.add_action(&act);
            }

            // ローカルの Spotify 取り込みプレイリスト向けメニュー
            if editable {
                if let Some(rec) = ctx_m.import_record(&pid_m) {
                    let sp_sec = gio::Menu::new();
                    sp_sec.append(Some("Spotify から更新"), Some("page.update-spotify"));
                    sp_sec.append(Some("Spotify と自動同期"), Some("page.auto-sync"));
                    sp_sec.append(Some("Spotify で開く"), Some("page.open-spotify"));
                    menu.append_section(None, &sp_sec);

                    let busy = ctx_m.is_import_busy(&pid_m);
                    let upd = gio::SimpleAction::new("update-spotify", None);
                    upd.set_enabled(
                        !busy
                            && store.connected()
                            && store.supports("playlist_add")
                            && store.supports("playlist_delete"),
                    );
                    {
                        let c = ctx_m.clone();
                        let n = pid_m.clone();
                        upd.connect_activate(move |_, _| c.update_spotify_import(&n));
                    }
                    group.add_action(&upd);

                    let auto_act =
                        gio::SimpleAction::new_stateful("auto-sync", None, &rec.auto_sync.to_variant());
                    auto_act.set_enabled(!busy);
                    {
                        let c = ctx_m.clone();
                        let n = pid_m.clone();
                        let dn = dname_m.clone();
                        let nw = note_w.clone();
                        auto_act.connect_change_state(move |act, val| {
                            let Some(en) = val.and_then(|v| v.get::<bool>()) else {
                                return;
                            };
                            if c.set_auto_sync(&n, en) {
                                act.set_state(&en.to_variant());
                                if let (Some(nl), Some(r2)) = (nw.upgrade(), c.import_record(&n)) {
                                    nl.set_text(&imported_note(&r2));
                                    nl.set_visible(true);
                                }
                                let s = if en {
                                    "自動で同期します"
                                } else {
                                    "自動では同期しません"
                                };
                                c.toast(&format!("「{dn}」を Spotify と{s}"));
                            }
                        });
                    }
                    group.add_action(&auto_act);

                    let open_sp = gio::SimpleAction::new("open-spotify", None);
                    {
                        let c = ctx_m.clone();
                        let u = rec.url.clone();
                        open_sp.connect_activate(move |_, _| c.open_uri(&u));
                    }
                    group.add_action(&open_sp);
                }
            } else if let Some(sref) = spotify_ref_for(&prov_m, &pid_m) {
                let sp_sec = gio::Menu::new();
                sp_sec.append(
                    Some("この PC に取り込む (自動同期)…"),
                    Some("page.import-this"),
                );
                sp_sec.append(Some("Spotify で開く"), Some("page.open-spotify"));
                menu.append_section(None, &sp_sec);

                let imp_this = gio::SimpleAction::new("import-this", None);
                imp_this.set_enabled(store.connected() && store.supports("playlist_add"));
                {
                    let c = ctx_m.clone();
                    let u = sref.url();
                    imp_this.connect_activate(move |_, _| c.open_spotify_import(&u));
                }
                group.add_action(&imp_this);

                let open_sp = gio::SimpleAction::new("open-spotify", None);
                {
                    let c = ctx_m.clone();
                    let u = sref.url();
                    open_sp.connect_activate(move |_, _| c.open_uri(&u));
                }
                group.add_action(&open_sp);
            }

            if editable {
                let del_sec = gio::Menu::new();
                del_sec.append(Some("プレイリストを削除…"), Some("page.delete"));
                menu.append_section(None, &del_sec);

                let del_act = gio::SimpleAction::new("delete", None);
                del_act.set_enabled(store.connected() && store.supports("playlist_delete"));
                {
                    let c = ctx_m.clone();
                    let n = pid_m.clone();
                    del_act.connect_activate(move |_, _| {
                        let dlg = adw::AlertDialog::builder()
                            .heading("プレイリストを削除しますか？")
                            .body(&format!("「{n}」をこの PC から削除します。"))
                            .build();
                        dlg.add_response("cancel", "キャンセル");
                        dlg.add_response("delete", "削除");
                        dlg.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
                        dlg.set_close_response("cancel");
                        let c2 = c.clone();
                        let n2 = n.clone();
                        dlg.connect_response(None, move |_, resp| {
                            if resp == "delete" {
                                let c3 = c2.clone();
                                let n3 = n2.clone();
                                c2.catalog().playlist_delete(
                                    &n2,
                                    Some(Box::new(move |r| {
                                        if r.ok {
                                            c3.forget_import(&n3);
                                            c3.refresh_local_playlists(true, None);
                                            c3.toast(&format!("「{n3}」を削除しました"));
                                            c3.navigate("playlists", NavParams::default());
                                        } else {
                                            c3.toast(&format!(
                                                "削除できませんでした: {}",
                                                r.message()
                                            ));
                                        }
                                    })),
                                );
                            }
                        });
                        dlg.present(c.window().as_ref());
                    });
                }
                group.add_action(&del_act);
            }

            hero_ref.insert_action_group("page", Some(&group));
            btn.set_menu_model(Some(&menu));
        });
    }

    if let Some(ref b) = empty_btn {
        let c = ctx.clone();
        let prov_e = provider.clone();
        let pid_e = pid.clone();
        b.connect_clicked(move |_| {
            if let Some(sref) = spotify_ref_for(&prov_e, &pid_e) {
                c.open_spotify_import(&sref.url());
            } else {
                c.open_spotify_import("");
            }
        });
    }

    // 曲リスト描画共通ヘルパー
    let render_tracks = {
        let ctx_r = ctx.clone();
        let list_w = list_box.downgrade();
        let stack_w = stack.downgrade();
        let empty_desc_w = empty_desc.downgrade();
        let empty_btn_w = empty_btn.as_ref().map(|b| b.downgrade());
        let meta_w = meta_lbl.downgrade();
        let play_w = play_btn.downgrade();
        let shuf_w = shuffle_btn.downgrade();
        let art_w = art.downgrade();
        let art_key_r = art_key.clone();
        let has_init_art = Cell::new(has_initial_img);
        let tracks_state_r = Rc::clone(&tracks_state);
        let rows_state_r = Rc::clone(&rows_state);
        let menu_ctx = if editable {
            format!("local:{pid}")
        } else {
            String::new()
        };
        Rc::new(move |tracks: Vec<Track>, cover_override: Option<String>| {
            let (Some(list_box_c), Some(stack_c), Some(empty_desc_c), Some(meta_lbl_c)) = (
                list_w.upgrade(),
                stack_w.upgrade(),
                empty_desc_w.upgrade(),
                meta_w.upgrade(),
            ) else {
                return;
            };
            while let Some(c) = list_box_c.first_child() {
                list_box_c.remove(&c);
            }
            rows_state_r.borrow_mut().clear();

            if tracks.is_empty() {
                meta_lbl_c.set_text("");
                if let Some(pb) = play_w.upgrade() {
                    pb.set_sensitive(false);
                }
                if let Some(sb) = shuf_w.upgrade() {
                    sb.set_sensitive(false);
                }
                if let Some(ref bw) = empty_btn_w {
                    if let Some(b) = bw.upgrade() {
                        b.set_visible(false);
                    }
                }
                empty_desc_c.set_text("このプレイリストには曲がありません。");
                empty_desc_c.set_visible(true);
                stack_c.set_visible_child_name("empty");
                *tracks_state_r.borrow_mut() = Vec::new();
                return;
            }

            if let Some(art_c) = art_w.upgrade() {
                if let Some(url) = cover_override.filter(|s| !s.is_empty()) {
                    has_init_art.set(true);
                    art_c.set_subject(
                        &ctx_r.artwork(),
                        ArtSubject::Url(url),
                        &art_key_r,
                        "playlist",
                    );
                } else if !has_init_art.get() {
                    if let Some(first) = tracks.first() {
                        has_init_art.set(true);
                        art_c.set_subject(
                            &ctx_r.artwork(),
                            ArtSubject::Track(first.clone()),
                            &art_key_r,
                            "playlist",
                        );
                    }
                }
            }

            let total_secs: f64 = tracks.iter().map(|t| t.duration as f64).sum();
            let dur = format_total_duration(total_secs);
            let mut parts = vec![format_count(tracks.len())];
            if !dur.is_empty() {
                parts.push(dur);
            }
            meta_lbl_c.set_text(&parts.join(" · "));

            if let Some(pb) = play_w.upgrade() {
                pb.set_sensitive(true);
            }
            if let Some(sb) = shuf_w.upgrade() {
                sb.set_sensitive(true);
            }

            let artwork = ctx_r.artwork();
            let cur_key = track_key(ctx_r.store().current_track().as_ref());
            let playing = ctx_r.store().status().state == "playing";
            let mut built_rows = Vec::with_capacity(tracks.len());
            for (i, tr) in tracks.iter().enumerate() {
                let c = ctx_r.clone();
                let t = tr.clone();
                let mc = menu_ctx.clone();
                let rh = TrackRowHandle::new(
                    &artwork,
                    tr.clone(),
                    "album",
                    Some(i + 1),
                    Some(i),
                    true,
                    None,
                    Rc::new(move || Some(c.track_menu(t.clone(), Some(i), &mc))),
                );
                let is_cur = !cur_key.is_empty() && track_key(Some(tr)) == cur_key;
                rh.set_current(is_cur, playing);
                list_box_c.append(&rh.row);
                built_rows.push(rh);
            }
            *rows_state_r.borrow_mut() = built_rows;
            *tracks_state_r.borrow_mut() = tracks;
            stack_c.set_visible_child_name("list");
        })
    };

    let load_tracks = {
        let ctx = ctx.clone();
        let provider = provider.clone();
        let pid = pid.clone();
        let stack_w = stack.downgrade();
        let empty_desc_w = empty_desc.downgrade();
        let empty_btn_w = empty_btn.as_ref().map(|b| b.downgrade());
        let sub_w = sub_lbl.downgrade();
        let note_w = note_lbl.downgrade();
        let serial = Rc::clone(&serial);
        let render = Rc::clone(&render_tracks);
        Rc::new(move |force: bool| {
            let Some(stack_c) = stack_w.upgrade() else {
                return;
            };
            let cur_serial = serial.get() + 1;
            serial.set(cur_serial);

            if provider == "youtube-account" {
                let pid_c = pid.clone();
                let ed_w2 = empty_desc_w.clone();
                let eb_w2 = empty_btn_w.clone();
                let note_w2 = note_w.clone();
                let serial_c = Rc::clone(&serial);
                let render_c = Rc::clone(&render);
                let stack_w2 = stack_c.downgrade();
                struct SendYtRes(
                    Option<Box<dyn FnOnce(Result<Vec<Track>, youtube_account::YouTubeAccountError>)>>,
                );
                unsafe impl Send for SendYtRes {}
                let cb = SendYtRes(Some(Box::new(move |res| {
                    if serial_c.get() != cur_serial {
                        return;
                    }
                    let Some(stack_inner) = stack_w2.upgrade() else {
                        return;
                    };
                    if let Some(nl) = note_w2.upgrade() {
                        nl.set_visible(false);
                    }
                    match res {
                        Ok(tracks) => render_c(tracks, None),
                        Err(e) => {
                            if let Some(ed) = ed_w2.upgrade() {
                                ed.set_text(&e.message);
                                ed.set_visible(true);
                            }
                            if let Some(ref bw) = eb_w2 {
                                if let Some(b) = bw.upgrade() {
                                    b.set_visible(false);
                                }
                            }
                            stack_inner.set_visible_child_name("empty");
                        }
                    }
                })));
                let _ = thread::Builder::new()
                    .name("yt-pl-tracks".to_string())
                    .spawn(move || {
                        let res = youtube_account::list_tracks(&pid_c);
                        glib::idle_add_once(move || {
                            let mut w = cb;
                            if let Some(f) = w.0.take() {
                                f(res);
                            }
                        });
                    });
                return;
            }

            let ctx_c = ctx.clone();
            let prov_c = provider.clone();
            let pid_c = pid.clone();
            let ed_w = empty_desc_w.clone();
            let eb_w = empty_btn_w.clone();
            let sub_w2 = sub_w.clone();
            let note_w2 = note_w.clone();
            let serial_c = Rc::clone(&serial);
            let render_c = Rc::clone(&render);

            ctx.catalog().tracks(&provider, &pid, force, move |res| {
                if serial_c.get() != cur_serial {
                    return;
                }
                let Some(stack_inner) = stack_c.downgrade().upgrade() else {
                    return;
                };
                match res {
                    Ok(tracks) => {
                        if editable {
                            let confirmed = ctx_c.imported_record(&pid_c, &tracks);
                            if let Some(nl) = note_w2.upgrade() {
                                if let Some(ref r) = confirmed {
                                    nl.set_text(&imported_note(r));
                                    nl.set_visible(true);
                                } else {
                                    nl.set_visible(false);
                                }
                            }
                            if let Some(sl) = sub_w2.upgrade() {
                                if let Some(ref r) = confirmed {
                                    sl.set_text(if r.subtitle.is_empty() {
                                        "Spotify"
                                    } else {
                                        &r.subtitle
                                    });
                                } else {
                                    sl.set_text(&ctx_c.provider_label(&prov_c));
                                }
                            }
                            let cov = confirmed.map(|r| r.cover_url).filter(|s| !s.is_empty());
                            render_c(tracks, cov);
                        } else {
                            if let Some(nl) = note_w2.upgrade() {
                                nl.set_visible(false);
                            }
                            render_c(tracks, None);
                        }
                    }
                    Err(resp) => {
                        // Spotify 所有・共同編集制限 (403) のときは公開埋め込みページへ自動フォールバック
                        if is_spotify_not_accessible(&resp.error) {
                            if let Some(sref) = spotify_ref_for(&prov_c, &pid_c) {
                                stack_inner.set_visible_child_name("loading");
                                let serial_f = Rc::clone(&serial_c);
                                let render_f = Rc::clone(&render_c);
                                let note_f = note_w2.clone();
                                let sub_f = sub_w2.clone();
                                let ed_f = ed_w.clone();
                                let eb_f = eb_w.clone();
                                let st_f = stack_inner.downgrade();
                                fetch_async(sref, move |pub_res| {
                                    if serial_f.get() != cur_serial {
                                        return;
                                    }
                                    let Some(st_ok) = st_f.upgrade() else {
                                        return;
                                    };
                                    match pub_res {
                                        Ok(imported) => {
                                            if let Some(sl) = sub_f.upgrade() {
                                                if !imported.subtitle.is_empty() {
                                                    sl.set_text(&imported.subtitle);
                                                }
                                            }
                                            if let Some(nl) = note_f.upgrade() {
                                                let mut note = "Spotify の公開ページから表示 · Spotify で再生します".to_string();
                                                if imported.truncated {
                                                    let ext = if imported.total > imported.count() {
                                                        format!(
                                                            "全 {} 曲のうち最初の {} 曲",
                                                            imported.total,
                                                            imported.count()
                                                        )
                                                    } else {
                                                        format!(
                                                            "最初の {} 曲 (公開ページは {EMBED_TRACK_CAP} 曲まで)",
                                                            imported.count()
                                                        )
                                                    };
                                                    note.push_str(" · ");
                                                    note.push_str(&ext);
                                                }
                                                nl.set_text(&note);
                                                nl.set_visible(true);
                                            }
                                            let cov = if imported.cover_url.is_empty() {
                                                None
                                            } else {
                                                Some(imported.cover_url.clone())
                                            };
                                            render_f(imported.tracks, cov);
                                        }
                                        Err(exc) => {
                                            if let Some(ed) = ed_f.upgrade() {
                                                ed.set_text(&exc.message);
                                                ed.set_visible(true);
                                            }
                                            if let Some(ref bw) = eb_f {
                                                if let Some(b) = bw.upgrade() {
                                                    b.set_visible(false);
                                                }
                                            }
                                            st_ok.set_visible_child_name("empty");
                                        }
                                    }
                                });
                                return;
                            }
                        }

                        let can_offer_import = spotify_ref_for(&prov_c, &pid_c).is_some()
                            && (is_spotify_owner_premium_required(&resp.error)
                                || is_spotify_not_accessible(&resp.error));
                        if let Some(ed) = ed_w.upgrade() {
                            let msg = if is_spotify_owner_premium_required(&resp.error) {
                                SPOTIFY_OWNER_PREMIUM.to_string()
                            } else {
                                resp.message()
                            };
                            ed.set_text(&msg);
                            ed.set_visible(true);
                        }
                        if let Some(ref bw) = eb_w {
                            if let Some(b) = bw.upgrade() {
                                b.set_visible(can_offer_import);
                            }
                        }
                        stack_inner.set_visible_child_name("empty");
                    }
                }
            });
        })
    };

    let make_source = {
        let p = provider.clone();
        let i = pid.clone();
        let n = display_name.clone();
        move || Source {
            provider: p.clone(),
            id: i.clone(),
            name: n.clone(),
        }
    };

    {
        let ctx_c = ctx.clone();
        let trs = Rc::clone(&tracks_state);
        let ms = make_source.clone();
        list_box.connect_row_activated(move |_, row| {
            let list = trs.borrow().clone();
            let idx = row.index().max(0) as usize;
            if idx < list.len() {
                ctx_c.play_tracks(&list, idx, Some(ms()));
            }
        });
    }
    {
        let ctx_c = ctx.clone();
        let trs = Rc::clone(&tracks_state);
        let ms = make_source.clone();
        play_btn.connect_clicked(move |_| {
            let list = trs.borrow().clone();
            if !list.is_empty() {
                ctx_c.store().set_shuffle(false);
                ctx_c.play_tracks(&list, 0, Some(ms()));
            }
        });
    }
    {
        let ctx_c = ctx.clone();
        let trs = Rc::clone(&tracks_state);
        let ms = make_source.clone();
        shuffle_btn.connect_clicked(move |_| {
            let list = trs.borrow().clone();
            if !list.is_empty() {
                ctx_c.store().set_shuffle(true);
                ctx_c.play_tracks(&list, 0, Some(ms()));
            }
        });
    }

    // 再生中の曲インジケータ同期
    {
        let page_w = sc.page.downgrade();
        let ctx_u = ctx.clone();
        let rows_u = Rc::clone(&rows_state);
        let update_cur = Rc::new(move || {
            if page_w.upgrade().is_none() {
                return;
            }
            let cur_key = track_key(ctx_u.store().current_track().as_ref());
            let playing = ctx_u.store().status().state == "playing";
            for rh in rows_u.borrow().iter() {
                let is_cur = !cur_key.is_empty() && track_key(Some(&rh.track)) == cur_key;
                rh.set_current(is_cur, playing);
            }
        });
        let u1 = Rc::clone(&update_cur);
        ctx.store().connect_track_changed(move || u1());
        let u2 = Rc::clone(&update_cur);
        ctx.store().connect_state_changed(move || u2());
    }

    if editable {
        let lt = Rc::clone(&load_tracks);
        ctx.connect_local_playlists_changed(move || lt(true));
    } else {
        let lt = Rc::clone(&load_tracks);
        let prov_watch = provider.clone();
        ctx.connect_account_playlists_changed(move |changed_prov| {
            if changed_prov == prov_watch {
                lt(true);
            }
        });
    }

    load_tracks(false);
    sc.page
}

fn make_grid() -> gtk::FlowBox {
    let flow = gtk::FlowBox::new();
    flow.add_css_class("music-grid");
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_column_spacing(18);
    flow.set_row_spacing(20);
    flow.set_homogeneous(true);
    flow.set_min_children_per_line(2);
    flow.set_max_children_per_line(12);
    flow
}

fn build_playlist_card(ctx: &AppContext, info: &PlaylistInfo) -> gtk::Button {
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
    let card = media_card(&ctx.artwork(), subj, &key, "playlist", &info.name, &sub, 156);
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
    card
}
