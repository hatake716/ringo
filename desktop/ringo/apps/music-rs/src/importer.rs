//! 「Spotify から取り込む」ダイアログ・置き換え・更新・自動同期。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use crate::artwork::ArtSubject;
use crate::common::log;
use crate::context::{AppContext, NavParams};
use crate::protocol::{playlist_name_problem, Response, Track};
use crate::spotify_import::{
    check_spotify_url, fetch_list, playlist_name_for, suggest_name, summary_line, truncated_note,
    ImportedList, SpotifyImportError, SpotifyRef,
};
use crate::widgets::{make_label, make_wrapped_label, Artwork};

const SYNC_INTERVAL_MS: u64 = 300_000;
const SYNC_BATCH: usize = 3;
const MISSING_TEXT: &str = "no such file or directory";

pub fn fetch_async<F: FnOnce(Result<ImportedList, SpotifyImportError>) + 'static>(
    target: SpotifyRef,
    callback: F,
) {
    struct SendCb(Option<Box<dyn FnOnce(Result<ImportedList, SpotifyImportError>) + 'static>>);
    unsafe impl Send for SendCb {}
    let cb_wrap = SendCb(Some(Box::new(callback)));

    let _ = thread::Builder::new()
        .name("cliamp-music-spotify-import".to_string())
        .spawn(move || {
            let res = fetch_list(&target);
            if let Err(ref exc) = res {
                if !exc.detail.is_empty() {
                    log(&format!("Spotify から取り込めません ({}): {}", exc.kind, exc.detail));
                }
            }
            glib::idle_add_once(move || {
                let mut w = cb_wrap;
                if let Some(cb) = w.0.take() {
                    cb(res);
                }
            });
        });
}

pub fn replace_local<F: FnOnce(Response) + 'static>(
    ctx: &AppContext,
    name: &str,
    tracks: Vec<Track>,
    callback: F,
) {
    let ctx_c = ctx.clone();
    let name_owned = name.to_string();
    let cb_rc = Rc::new(RefCell::new(Some(Box::new(callback) as Box<dyn FnOnce(Response)>)));

    ctx.catalog().tracks("local", name, true, move |cur_res| {
        let backup_path = cur_res
            .as_ref()
            .ok()
            .and_then(|old| ctx_c.imports().borrow().backup(&name_owned, old));
        let old_tracks = cur_res.ok().unwrap_or_default();

        let ctx_d = ctx_c.clone();
        let name_d = name_owned.clone();
        let cb_d = Rc::clone(&cb_rc);
        ctx_c.catalog().playlist_delete(
            &name_owned,
            Some(Box::new(move |del_resp: Response| {
                if !del_resp.ok && !del_resp.error.contains(MISSING_TEXT) {
                    ctx_d.imports().borrow().drop_backup(backup_path.as_deref());
                    if let Some(cb) = cb_d.borrow_mut().take() {
                        cb(del_resp);
                    }
                    return;
                }
                let ctx_a = ctx_d.clone();
                let name_a = name_d.clone();
                let cb_a = Rc::clone(&cb_d);
                ctx_d.catalog().playlist_add(
                    &name_d,
                    &tracks,
                    Some(Box::new(move |add_resp: Response| {
                        if add_resp.ok {
                            ctx_a.imports().borrow().drop_backup(backup_path.as_deref());
                            if let Some(cb) = cb_a.borrow_mut().take() {
                                cb(add_resp);
                            }
                            return;
                        }
                        if !old_tracks.is_empty() {
                            let ctx_r = ctx_a.clone();
                            let cb_r = Rc::clone(&cb_a);
                            let bp = backup_path.clone();
                            ctx_a.catalog().playlist_add(
                                &name_a,
                                &old_tracks,
                                Some(Box::new(move |restored: Response| {
                                    if restored.ok {
                                        ctx_r.imports().borrow().drop_backup(bp.as_deref());
                                    }
                                    if let Some(cb) = cb_r.borrow_mut().take() {
                                        cb(add_resp);
                                    }
                                })),
                            );
                        } else {
                            if let Some(cb) = cb_a.borrow_mut().take() {
                                cb(add_resp);
                            }
                        }
                    })),
                );
            })),
        );
    });
}

pub fn open_dialog(ctx: &AppContext, initial_url: &str) {
    let dialog = adw::AlertDialog::builder()
        .heading("Spotify から取り込む")
        .body("公開プレイリストかアルバムのリンクを貼り付けてください。\n取り込んだ曲は Spotify で再生します。")
        .build();
    dialog.add_css_class("music-import-dialog");
    dialog.add_response("cancel", "キャンセル");
    dialog.add_response("import", "取り込む");
    dialog.set_response_appearance("import", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("import"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("import", false);

    let form = gtk::Box::new(gtk::Orientation::Vertical, 8);
    form.set_size_request(420, -1);

    let url_entry = gtk::Entry::new();
    url_entry.add_css_class("music-import-entry");
    url_entry.set_placeholder_text(Some("https://open.spotify.com/playlist/…"));
    if !initial_url.is_empty() {
        url_entry.set_text(initial_url);
    }
    form.append(&url_entry);

    let url_hint = make_label(
        "Spotify の「共有」→「リンクをコピー」で出る open.spotify.com のリンク",
        &["music-import-hint"],
        0.0,
        true,
    );
    form.append(&url_hint);

    let well = gtk::Stack::new();
    well.add_css_class("music-import-well");
    well.set_size_request(-1, 76);

    let idle_lbl = make_wrapped_label(
        "リンクを貼ると、ここにプレイリストの名前と曲数が出ます",
        &["music-import-placeholder"],
        0.0,
        2,
    );
    well.add_named(&idle_lbl, Some("idle"));

    let loading_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let sp = gtk::Spinner::builder().spinning(true).build();
    sp.set_size_request(24, 24);
    loading_box.append(&sp);
    loading_box.append(&make_label("Spotify から読み込んでいます…", &["music-import-loading"], 0.0, true));
    well.add_named(&loading_box, Some("loading"));

    let err_lbl = make_wrapped_label("", &["music-import-error"], 0.0, 3);
    well.add_named(&err_lbl, Some("error"));

    let preview_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let preview_art = Artwork::new(56, 56, 6.0, false, true);
    preview_box.append(&preview_art);
    let preview_texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    preview_texts.set_valign(gtk::Align::Center);
    preview_texts.set_hexpand(true);
    let preview_title = make_label("", &["music-import-title"], 0.0, true);
    let preview_sub = make_label("", &["music-import-summary"], 0.0, true);
    preview_texts.append(&preview_title);
    preview_texts.append(&preview_sub);
    preview_box.append(&preview_texts);
    well.add_named(&preview_box, Some("preview"));
    well.set_visible_child_name("idle");
    form.append(&well);

    form.append(&make_label("プレイリストの名前", &["music-import-label"], 0.0, false));
    let name_entry = gtk::Entry::new();
    name_entry.add_css_class("music-import-entry");
    name_entry.set_sensitive(false);
    name_entry.set_activates_default(true);
    form.append(&name_entry);

    let name_hint = make_label("", &["music-import-hint"], 0.0, true);
    name_hint.set_size_request(-1, 20);
    form.append(&name_hint);

    let auto_sync_chk = gtk::CheckButton::with_label("Spotify と自動で同期する");
    auto_sync_chk.set_active(true);
    form.append(&auto_sync_chk);

    dialog.set_extra_child(Some(&form));

    struct DlgState {
        fetched: Option<ImportedList>,
        token: u64,
        timer: Option<glib::SourceId>,
    }
    let st = Rc::new(RefCell::new(DlgState {
        fetched: None,
        token: 0,
        timer: None,
    }));

    let update_can_import = {
        let dialog = dialog.clone();
        let name_entry = name_entry.clone();
        let name_hint = name_hint.clone();
        let st = Rc::clone(&st);
        let ctx = ctx.clone();
        move || {
            let has_list = st.borrow().fetched.is_some();
            let name = name_entry.text().trim().to_string();
            let prob = if has_list {
                playlist_name_problem(&name)
            } else {
                ""
            };
            name_hint.set_text(prob);
            let can = has_list
                && prob.is_empty()
                && ctx.store().connected()
                && ctx.store().supports("playlist_add");
            dialog.set_response_enabled("import", can);
        }
    };

    let trigger_fetch = {
        let well = well.clone();
        let err_lbl = err_lbl.clone();
        let preview_art = preview_art.clone();
        let preview_title = preview_title.clone();
        let preview_sub = preview_sub.clone();
        let name_entry = name_entry.clone();
        let st = Rc::clone(&st);
        let ctx = ctx.clone();
        let update_can = update_can_import.clone();
        move |text: String| {
            let (ref_opt, reason) = check_spotify_url(&text);
            st.borrow_mut().token += 1;
            let tok = st.borrow().token;
            st.borrow_mut().fetched = None;
            name_entry.set_sensitive(false);
            update_can();

            if text.trim().is_empty() {
                well.set_visible_child_name("idle");
                return;
            }
            let Some(r) = ref_opt else {
                err_lbl.set_text(&reason);
                well.set_visible_child_name("error");
                return;
            };
            well.set_visible_child_name("loading");
            let well_c = well.clone();
            let err_c = err_lbl.clone();
            let art_c = preview_art.clone();
            let title_c = preview_title.clone();
            let sub_c = preview_sub.clone();
            let name_c = name_entry.clone();
            let st_c = Rc::clone(&st);
            let ctx_c = ctx.clone();
            let update_c = update_can.clone();
            fetch_async(r, move |res| {
                if st_c.borrow().token != tok {
                    return;
                }
                match res {
                    Ok(list) => {
                        title_c.set_text(&list.name);
                        sub_c.set_text(&summary_line(&list));
                        let subj = if !list.cover_url.is_empty() {
                            ArtSubject::Url(list.cover_url.clone())
                        } else {
                            ArtSubject::Placeholder {
                                key: list.url(),
                                kind: "playlist".to_string(),
                            }
                        };
                        art_c.set_subject(&ctx_c.artwork(), subj, &list.url(), "playlist");
                        let suggested = suggest_name(&playlist_name_for(&list), &ctx_c.local_playlists());
                        name_c.set_text(&suggested);
                        name_c.set_sensitive(true);
                        st_c.borrow_mut().fetched = Some(list);
                        well_c.set_visible_child_name("preview");
                        update_c();
                    }
                    Err(e) => {
                        err_c.set_text(&e.message);
                        well_c.set_visible_child_name("error");
                        update_c();
                    }
                }
            });
        }
    };

    {
        let st_c = Rc::clone(&st);
        let tf = trigger_fetch.clone();
        url_entry.connect_changed(move |e| {
            let text = e.text().to_string();
            if let Some(id) = st_c.borrow_mut().timer.take() {
                id.remove();
            }
            let st2 = Rc::clone(&st_c);
            let tf2 = tf.clone();
            let id = glib::timeout_add_local_once(Duration::from_millis(350), move || {
                st2.borrow_mut().timer = None;
                tf2(text);
            });
            st_c.borrow_mut().timer = Some(id);
        });
    }
    {
        let update_c = update_can_import.clone();
        name_entry.connect_changed(move |_| update_c());
    }
    {
        let ctx_c = ctx.clone();
        let name_c = name_entry.clone();
        let auto_c = auto_sync_chk.clone();
        let st_c = Rc::clone(&st);
        dialog.connect_response(None, move |_, resp| {
            if let Some(id) = st_c.borrow_mut().timer.take() {
                id.remove();
            }
            if resp != "import" {
                return;
            }
            let Some(list) = st_c.borrow().fetched.clone() else {
                return;
            };
            let name = name_c.text().trim().to_string();
            if !playlist_name_problem(&name).is_empty() {
                return;
            }
            let want_auto = auto_c.is_active();
            ctx_c.set_import_busy(&name, true);
            let ctx_s = ctx_c.clone();
            let name_s = name.clone();
            let list_s = list.clone();
            replace_local(&ctx_c, &name, list.tracks.clone(), move |r| {
                ctx_s.set_import_busy(&name_s, false);
                if !r.ok {
                    ctx_s.toast(&format!("取り込めませんでした: {}", r.message()));
                    return;
                }
                {
                    let imp_rc = ctx_s.imports();
                    let mut imp = imp_rc.borrow_mut();
                    imp.record(&name_s, &list_s, false);
                    if want_auto {
                        imp.set_auto_sync(&name_s, true, false);
                    }
                    imp.mark_synced(&name_s, true);
                }
                ctx_s.refresh_local_playlists(true, None);
                ctx_s.emit_local_playlists_changed();
                let note = truncated_note(list_s.truncated, list_s.count(), list_s.total);
                let msg = if note.is_empty() {
                    format!("「{name_s}」を取り込みました ({} 曲)", list_s.count())
                } else {
                    format!("「{name_s}」を取り込みました — {note}")
                };
                ctx_s.toast(&msg);
                ctx_s.navigate(
                    "playlist",
                    NavParams {
                        provider: "local".to_string(),
                        id: name_s.clone(),
                        name: name_s,
                        ..Default::default()
                    },
                );
            });
        });
    }

    dialog.present(ctx.window().as_ref());
    if !initial_url.is_empty() {
        trigger_fetch(initial_url.to_string());
    }
}

pub fn update_import(ctx: &AppContext, name: &str) {
    if ctx.is_import_busy(name) {
        ctx.toast("すでに更新中です");
        return;
    }
    let Some(rec) = ctx.import_record(name) else {
        ctx.toast("Spotify から取り込んだ記録が見つかりません");
        return;
    };
    let Ok(r) = crate::spotify_import::parse_spotify_url(&rec.url) else {
        ctx.toast("取り込み元の URL が不正です");
        return;
    };
    ctx.set_import_busy(name, true);
    ctx.toast(&format!("「{name}」を Spotify から読み直しています…"));
    let ctx_c = ctx.clone();
    let name_owned = name.to_string();
    let was_auto = rec.auto_sync;
    fetch_async(r, move |res| {
        let Ok(list) = res else {
            ctx_c.set_import_busy(&name_owned, false);
            if let Err(e) = res {
                ctx_c.toast(&format!("「{name_owned}」を更新できませんでした: {}", e.message));
            }
            return;
        };
        let ctx_t = ctx_c.clone();
        let name_t = name_owned.clone();
        ctx_c.catalog().tracks("local", &name_owned, true, move |cur_res| {
            if let Err(ref e) = cur_res {
                if e.error.contains(MISSING_TEXT) {
                    ctx_t.forget_import(&name_t);
                    ctx_t.set_import_busy(&name_t, false);
                    ctx_t.refresh_local_playlists(true, None);
                    ctx_t.toast(&format!(
                        "「{name_t}」が見つかりません (削除されたか、名前が変わりました)"
                    ));
                    return;
                }
            }
            if let Ok(ref current) = cur_res {
                let cur_paths: Vec<String> = current.iter().map(|t| t.for_playback().path).collect();
                let new_paths: Vec<String> = list.tracks.iter().map(|t| t.for_playback().path).collect();
                if cur_paths == new_paths {
                    {
                        let imp_rc = ctx_t.imports();
                        let mut imp = imp_rc.borrow_mut();
                        imp.record(&name_t, &list, false);
                        if was_auto {
                            imp.set_auto_sync(&name_t, true, false);
                        }
                        imp.mark_synced(&name_t, true);
                    }
                    ctx_t.set_import_busy(&name_t, false);
                    ctx_t.emit_local_playlists_changed();
                    ctx_t.toast(&format!("「{name_t}」はもう最新です ({} 曲)", list.count()));
                    return;
                }
            }
            let ctx_s = ctx_t.clone();
            let name_s = name_t.clone();
            let list_s = list.clone();
            replace_local(&ctx_t, &name_t, list.tracks.clone(), move |resp| {
                ctx_s.set_import_busy(&name_s, false);
                if !resp.ok {
                    ctx_s.toast(&format!("「{name_s}」を更新できませんでした: {}", resp.message()));
                    return;
                }
                {
                    let imp_rc = ctx_s.imports();
                    let mut imp = imp_rc.borrow_mut();
                    imp.record(&name_s, &list_s, false);
                    if was_auto {
                        imp.set_auto_sync(&name_s, true, false);
                    }
                    imp.mark_synced(&name_s, true);
                }
                ctx_s.refresh_local_playlists(true, None);
                ctx_s.emit_local_playlists_changed();
                ctx_s.toast(&format!("「{name_s}」を更新しました ({} 曲)", list_s.count()));
            });
        });
    });
}

pub fn sync_all(
    ctx: &AppContext,
    callback: Option<Box<dyn FnOnce(usize, usize) + 'static>>,
) -> (usize, usize) {
    let store = ctx.store();
    if !store.connected() {
        if let Some(cb) = callback {
            cb(0, 0);
        }
        return (0, 0);
    }
    // Spotify アカウントのプレイリスト一覧・曲キャッシュも最新化する
    ctx.catalog().invalidate(Some("spotify"));
    ctx.emit_account_playlists_changed("spotify");

    if !store.supports("playlist_add") || !store.supports("playlist_delete") {
        if let Some(cb) = callback {
            cb(0, 0);
        }
        return (0, 0);
    }

    let all_names = ctx.imports().borrow_mut().auto_sync_names();
    let total = all_names.len();
    let due: Vec<String> = all_names
        .into_iter()
        .filter(|n| !ctx.is_import_busy(n))
        .collect();
    let due_count = due.len();
    if due_count == 0 {
        if let Some(cb) = callback {
            cb(0, 0);
        }
        return (0, total);
    }

    let first_len = due_count.min(SYNC_BATCH);
    let rest: Vec<String> = if due_count > SYNC_BATCH {
        due[SYNC_BATCH..].to_vec()
    } else {
        Vec::new()
    };
    let updated = Rc::new(Cell::new(0usize));

    if rest.is_empty() {
        let pending = Rc::new(Cell::new(first_len));
        let cb_rc = Rc::new(RefCell::new(callback));
        for name in due.into_iter().take(SYNC_BATCH) {
            let p = Rc::clone(&pending);
            let u = Rc::clone(&updated);
            let cbr = Rc::clone(&cb_rc);
            sync_one(
                ctx,
                &name,
                Some(Box::new(move |changed| {
                    if changed {
                        u.set(u.get() + 1);
                    }
                    let rem = p.get().saturating_sub(1);
                    p.set(rem);
                    if rem == 0 {
                        if let Some(cb) = cbr.borrow_mut().take() {
                            cb(u.get(), due_count);
                        }
                    }
                })),
            );
        }
    } else {
        let pending_first = Rc::new(Cell::new(first_len));
        let rest_rc = Rc::new(RefCell::new(Some((rest, callback))));
        for name in due.into_iter().take(SYNC_BATCH) {
            let pf = Rc::clone(&pending_first);
            let rr = Rc::clone(&rest_rc);
            let u = Rc::clone(&updated);
            let ctx2 = ctx.clone();
            sync_one(
                ctx,
                &name,
                Some(Box::new(move |changed| {
                    if changed {
                        u.set(u.get() + 1);
                    }
                    let rem_first = pf.get().saturating_sub(1);
                    pf.set(rem_first);
                    if rem_first == 0 {
                        if let Some((remaining, cb)) = rr.borrow_mut().take() {
                            queue_remaining(&ctx2, remaining, cb, Rc::clone(&u), due_count);
                        }
                    }
                })),
            );
        }
    }
    (due_count, total)
}

fn queue_remaining(
    ctx: &AppContext,
    mut remaining: Vec<String>,
    callback: Option<Box<dyn FnOnce(usize, usize) + 'static>>,
    updated: Rc<Cell<usize>>,
    checked: usize,
) {
    if remaining.is_empty() {
        if let Some(cb) = callback {
            cb(updated.get(), checked);
        }
        return;
    }
    let name = remaining.remove(0);
    let ctx2 = ctx.clone();
    sync_one(
        ctx,
        &name,
        Some(Box::new(move |changed| {
            if changed {
                updated.set(updated.get() + 1);
            }
            queue_remaining(&ctx2, remaining, callback, updated, checked);
        })),
    );
}

pub fn start_auto_sync(ctx: &AppContext) {
    let interval_ms = std::env::var("CLIAMP_MUSIC_SYNC_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(|n| n.max(200))
        .unwrap_or(SYNC_INTERVAL_MS);

    // 起動後、cliamp に接続されたタイミングで初回のバックグラウンド同期を 1 度走らせる
    let initial_ran = Rc::new(Cell::new(false));
    let schedule_initial = |ctx_i: &AppContext, flag: &Rc<Cell<bool>>| {
        if flag.get() || !ctx_i.store().connected() {
            return;
        }
        flag.set(true);
        let c = ctx_i.clone();
        glib::timeout_add_local_once(Duration::from_millis(2000), move || {
            sync_all(&c, None);
        });
    };
    schedule_initial(ctx, &initial_ran);
    {
        let ctx_conn = ctx.clone();
        let flag = Rc::clone(&initial_ran);
        ctx.store().connect_connection_changed(move || {
            if !flag.get() && ctx_conn.store().connected() {
                flag.set(true);
                let c = ctx_conn.clone();
                glib::timeout_add_local_once(Duration::from_millis(2000), move || {
                    sync_all(&c, None);
                });
            }
        });
    }

    let ctx_c = ctx.clone();
    let id = glib::timeout_add_local(Duration::from_millis(interval_ms), move || {
        sync_all(&ctx_c, None);
        glib::ControlFlow::Continue
    });
    ctx.set_sync_timer(Some(id));
}

fn sync_one(ctx: &AppContext, name: &str, done: Option<Box<dyn FnOnce(bool) + 'static>>) {
    if ctx.is_import_busy(name) {
        if let Some(cb) = done {
            cb(false);
        }
        return;
    }
    let Some(rec) = ctx.import_record(name) else {
        if let Some(cb) = done {
            cb(false);
        }
        return;
    };
    let Ok(r) = crate::spotify_import::parse_spotify_url(&rec.url) else {
        if let Some(cb) = done {
            cb(false);
        }
        return;
    };
    ctx.set_import_busy(name, true);
    let was_auto = rec.auto_sync;
    let ctx_c = ctx.clone();
    let name_owned = name.to_string();
    let done_rc = Rc::new(RefCell::new(done));

    fetch_async(r, move |fetched| {
        let Ok(list) = fetched else {
            ctx_c.set_import_busy(&name_owned, false);
            if let Some(cb) = done_rc.borrow_mut().take() {
                cb(false);
            }
            return;
        };
        let ctx_t = ctx_c.clone();
        let name_t = name_owned.clone();
        let done_t = Rc::clone(&done_rc);
        ctx_c.catalog().tracks("local", &name_owned, true, move |cur_res| {
            let Ok(current) = cur_res else {
                if let Err(e) = cur_res {
                    if e.error.contains(MISSING_TEXT) {
                        ctx_t.forget_import(&name_t);
                        ctx_t.refresh_local_playlists(true, None);
                    }
                }
                ctx_t.set_import_busy(&name_t, false);
                if let Some(cb) = done_t.borrow_mut().take() {
                    cb(false);
                }
                return;
            };
            if !current.is_empty() && ctx_t.imported_record(&name_t, &current).is_none() {
                ctx_t.set_import_busy(&name_t, false);
                ctx_t.emit_local_playlists_changed();
                if let Some(cb) = done_t.borrow_mut().take() {
                    cb(false);
                }
                return;
            }
            let cur_paths: Vec<String> = current.iter().map(|t| t.for_playback().path).collect();
            let new_paths: Vec<String> = list.tracks.iter().map(|t| t.for_playback().path).collect();
            if cur_paths == new_paths {
                {
                    let imp_rc = ctx_t.imports();
                    let mut imp = imp_rc.borrow_mut();
                    imp.record(&name_t, &list, false);
                    if was_auto {
                        imp.set_auto_sync(&name_t, true, false);
                    }
                    imp.mark_synced(&name_t, true);
                }
                ctx_t.set_import_busy(&name_t, false);
                if let Some(cb) = done_t.borrow_mut().take() {
                    cb(false);
                }
                return;
            }
            let ctx_s = ctx_t.clone();
            let name_s = name_t.clone();
            let list_s = list.clone();
            let done_s = Rc::clone(&done_t);
            replace_local(&ctx_t, &name_t, list.tracks.clone(), move |resp| {
                ctx_s.set_import_busy(&name_s, false);
                if !resp.ok {
                    ctx_s.refresh_local_playlists(true, None);
                    ctx_s.toast(&format!(
                        "「{name_s}」の自動同期で置き換えられませんでした: {}",
                        resp.message()
                    ));
                    if let Some(cb) = done_s.borrow_mut().take() {
                        cb(false);
                    }
                    return;
                }
                {
                    let imp_rc = ctx_s.imports();
                    let mut imp = imp_rc.borrow_mut();
                    imp.record(&name_s, &list_s, false);
                    if was_auto {
                        imp.set_auto_sync(&name_s, true, false);
                    }
                    imp.mark_synced(&name_s, true);
                }
                ctx_s.refresh_local_playlists(true, None);
                ctx_s.emit_local_playlists_changed();
                ctx_s.toast(&format!(
                    "「{name_s}」を Spotify と同期しました ({} 曲)",
                    list_s.count()
                ));
                if let Some(cb) = done_s.borrow_mut().take() {
                    cb(true);
                }
            });
        });
    });
}
