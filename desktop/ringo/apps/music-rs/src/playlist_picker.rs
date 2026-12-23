//! プレイリストに追加する窓 (このPC / Spotify / YouTube Music)。

use std::cell::RefCell;
use std::rc::Rc;
use std::thread;

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use serde_json::{Map, Value};

use crate::context::AppContext;
use crate::protocol::{valid_playlist_name, Response, Track};
use crate::youtube_account;

const SOURCES: &[&str] = &["このPC", "Spotify", "YouTube Music"];
const SOURCE_KEYS: &[&str] = &["local", "spotify", "youtube"];

pub fn present_picker(ctx: &AppContext, tracks: Vec<Track>) {
    let tracks: Vec<Track> = tracks
        .into_iter()
        .filter(|t| !t.path.is_empty() && !t.live && !t.unplayable)
        .collect();
    if tracks.is_empty() {
        ctx.toast("追加できる曲がありません");
        return;
    }

    let body = if tracks.len() == 1 {
        tracks[0].display_title()
    } else {
        format!("{} 曲", tracks.len())
    };
    let dialog = adw::AlertDialog::builder()
        .heading("プレイリストに追加")
        .body(&body)
        .build();
    dialog.add_response("cancel", "キャンセル");
    dialog.add_response("add", "追加");
    dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("add"));
    dialog.set_close_response("cancel");

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 12);
    vbox.set_margin_top(6);
    vbox.set_margin_bottom(6);
    vbox.set_margin_start(6);
    vbox.set_margin_end(6);

    let source = gtk::DropDown::from_strings(SOURCES);
    source.set_hexpand(true);
    vbox.append(&source);

    let dest = gtk::DropDown::new(None::<gio::ListModel>, None::<gtk::Expression>);
    dest.set_hexpand(true);
    vbox.append(&dest);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("新しいプレイリストの名前"));
    entry.set_activates_default(true);
    entry.set_visible(false);
    vbox.append(&entry);

    let connect_btn = gtk::Button::with_label("Google アカウントを接続…");
    connect_btn.set_halign(gtk::Align::Start);
    connect_btn.set_visible(false);
    vbox.append(&connect_btn);

    let status = gtk::Label::builder().xalign(0.0).wrap(true).build();
    status.set_visible(false);
    vbox.append(&status);

    dialog.set_extra_child(Some(&vbox));

    struct PickerState {
        dests: Vec<(String, String)>,
        ready: bool,
    }
    let st = Rc::new(RefCell::new(PickerState {
        dests: Vec::new(),
        ready: false,
    }));

    let update_enabled = {
        let dialog = dialog.clone();
        let dest = dest.clone();
        let entry = entry.clone();
        let st = Rc::clone(&st);
        move || {
            let s = st.borrow();
            if !s.ready {
                dialog.set_response_enabled("add", false);
                return;
            }
            let sel = dest.selected() as usize;
            let is_new = sel >= s.dests.len();
            entry.set_visible(is_new);
            let ok = if is_new {
                valid_playlist_name(&entry.text())
            } else {
                true
            };
            dialog.set_response_enabled("add", ok);
        }
    };

    let set_dests = {
        let dest = dest.clone();
        let st = Rc::clone(&st);
        let update_enabled = update_enabled.clone();
        move |rows: Vec<(String, String)>| {
            let mut names: Vec<String> = rows.iter().map(|(_, n)| n.clone()).collect();
            names.push("新しいプレイリスト…".to_string());
            let str_refs: Vec<&str> = names.iter().map(String::as_str).collect();
            {
                let mut s = st.borrow_mut();
                s.dests = rows;
                s.ready = true;
            }
            dest.set_model(Some(&gtk::StringList::new(&str_refs)));
            dest.set_selected(0);
            update_enabled();
        }
    };

    let load_source = {
        let ctx = ctx.clone();
        let status = status.clone();
        let connect_btn = connect_btn.clone();
        let dest = dest.clone();
        let st = Rc::clone(&st);
        let set_dests = set_dests.clone();
        let update_enabled = update_enabled.clone();
        move |src_idx: u32| {
            let key = SOURCE_KEYS.get(src_idx as usize).copied().unwrap_or("local");
            st.borrow_mut().ready = false;
            status.set_visible(false);
            connect_btn.set_visible(false);
            dest.set_visible(true);
            update_enabled();

            match key {
                "local" => {
                    let rows: Vec<(String, String)> = ctx
                        .local_playlists()
                        .into_iter()
                        .map(|n| (n.clone(), n))
                        .collect();
                    set_dests(rows);
                }
                "spotify" => {
                    if !ctx.store().supports("spotify_save") {
                        status.set_text("Spotify に保存できません");
                        status.set_visible(true);
                        dest.set_visible(false);
                        return;
                    }
                    let status_c = status.clone();
                    let set_d = set_dests.clone();
                    ctx.client().request(
                        "spotify_destinations",
                        Map::new(),
                        None,
                        None,
                        Some(Box::new(move |resp: Response| {
                            if !resp.ok {
                                status_c.set_text(&resp.message());
                                status_c.set_visible(true);
                                return;
                            }
                            let rows: Vec<(String, String)> = resp
                                .data
                                .get("playlists")
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|v| {
                                            let id = v.get("id")?.as_str()?.to_string();
                                            let name = v.get("name")?.as_str()?.to_string();
                                            Some((id, name))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            set_d(rows);
                        })),
                    );
                }
                "youtube" => {
                    if !youtube_account::is_connected() {
                        status.set_text("Google アカウントが接続されていません。");
                        status.set_visible(true);
                        connect_btn.set_visible(true);
                        dest.set_visible(false);
                        return;
                    }
                    status.set_text("YouTube Music のプレイリストを読み込んでいます…");
                    status.set_visible(true);
                    let status_w = status.downgrade();
                    struct SendCb(
                        Option<Box<dyn FnOnce(Result<Vec<(String, String)>, String>)>>,
                    );
                    unsafe impl Send for SendCb {}
                    let set_d = set_dests.clone();
                    let cb_wrap = SendCb(Some(Box::new(move |res| match res {
                        Ok(rows) => {
                            if let Some(st_l) = status_w.upgrade() {
                                st_l.set_visible(false);
                            }
                            set_d(rows);
                        }
                        Err(e) => {
                            if let Some(st_l) = status_w.upgrade() {
                                st_l.set_text(&e);
                                st_l.set_visible(true);
                            }
                        }
                    })));
                    let _ = thread::Builder::new()
                        .name("yt-list-pl".to_string())
                        .spawn(move || {
                            let res = youtube_account::list_playlists().map_err(|e| e.message);
                            glib::idle_add_once(move || {
                                let mut w = cb_wrap;
                                if let Some(f) = w.0.take() {
                                    f(res);
                                }
                            });
                        });
                }
                _ => {}
            }
        }
    };

    {
        let ls = load_source.clone();
        source.connect_selected_notify(move |dd| ls(dd.selected()));
    }
    {
        let ue = update_enabled.clone();
        dest.connect_selected_notify(move |_| ue());
    }
    {
        let ue = update_enabled.clone();
        entry.connect_changed(move |_| ue());
    }
    {
        let ctx_c = ctx.clone();
        let ls = load_source.clone();
        connect_btn.connect_clicked(move |_| {
            let fd = gtk::FileDialog::builder()
                .title("Google デスクトップ OAuth クライアントの JSON を選択")
                .build();
            let ls2 = ls.clone();
            let ctx2 = ctx_c.clone();
            fd.open(ctx_c.window().as_ref(), None::<&gio::Cancellable>, move |res| {
                let Ok(file) = res else { return };
                let Some(path) = file.path() else { return };
                ctx2.toast("ブラウザで Google アカウントを認証してください…");
                struct SendDone(Option<Box<dyn FnOnce(Result<(), String>)>>);
                unsafe impl Send for SendDone {}
                let done = SendDone(Some(Box::new(move |r| match r {
                    Ok(()) => {
                        ctx2.toast("Google アカウントを接続しました");
                        ls2(2);
                    }
                    Err(e) => {
                        ctx2.toast(&format!("接続できませんでした: {e}"));
                    }
                })));
                let _ = thread::Builder::new()
                    .name("yt-oauth".to_string())
                    .spawn(move || {
                        let r = youtube_account::authorize(&path).map_err(|e| e.message);
                        glib::idle_add_once(move || {
                            let mut w = done;
                            if let Some(f) = w.0.take() {
                                f(r);
                            }
                        });
                    });
            });
        });
    }

    {
        let ctx_c = ctx.clone();
        let source_c = source.clone();
        let dest_c = dest.clone();
        let entry_c = entry.clone();
        let st_c = Rc::clone(&st);
        dialog.connect_response(None, move |_, resp| {
            if resp != "add" {
                return;
            }
            let key = SOURCE_KEYS
                .get(source_c.selected() as usize)
                .copied()
                .unwrap_or("local");
            let sel = dest_c.selected() as usize;
            let dests = st_c.borrow().dests.clone();
            let is_new = sel >= dests.len();
            let new_name = entry_c.text().trim().to_string();

            match key {
                "local" => {
                    let target_name = if is_new {
                        new_name
                    } else {
                        dests[sel].1.clone()
                    };
                    ctx_c.add_to_playlist(&target_name, &tracks);
                }
                "spotify" => {
                    let uris: Vec<Value> = tracks
                        .iter()
                        .filter_map(|t| t.spotify_id().map(|id| Value::String(format!("spotify:track:{id}"))))
                        .collect();
                    if uris.is_empty() {
                        ctx_c.toast("Spotify の曲 ID が見つかりません");
                        return;
                    }
                    let mut fields = Map::new();
                    fields.insert("uris".into(), Value::Array(uris));
                    if is_new {
                        fields.insert("new_name".into(), Value::String(new_name.clone()));
                    } else {
                        fields.insert("playlist_id".into(), Value::String(dests[sel].0.clone()));
                    }
                    let ctx2 = ctx_c.clone();
                    ctx_c.client().request(
                        "spotify_save",
                        fields,
                        None,
                        None,
                        Some(Box::new(move |r: Response| {
                            if r.ok {
                                ctx2.catalog().invalidate(Some("spotify"));
                                ctx2.emit_account_playlists_changed("spotify");
                                ctx2.toast("Spotify のプレイリストに追加しました");
                            } else {
                                ctx2.toast(&format!("Spotify に保存できませんでした: {}", r.message()));
                            }
                        })),
                    );
                }
                "youtube" => {
                    let vids: Vec<String> = tracks.iter().filter_map(|t| t.youtube_id()).collect();
                    if vids.is_empty() {
                        ctx_c.toast("YouTube の動画 ID が見つかりません");
                        return;
                    }
                    let target_id = if is_new { None } else { Some(dests[sel].0.clone()) };
                    let ctx2 = ctx_c.clone();
                    struct SendDone(Option<Box<dyn FnOnce(Result<usize, String>)>>);
                    unsafe impl Send for SendDone {}
                    let done = SendDone(Some(Box::new(move |r| match r {
                        Ok(n) => {
                            ctx2.emit_account_playlists_changed("youtube-account");
                            ctx2.toast(&format!("YouTube Music に {n} 曲追加しました"));
                        }
                        Err(e) => {
                            ctx2.toast(&format!("YouTube Music に追加できませんでした: {e}"));
                        }
                    })));
                    let _ = thread::Builder::new()
                        .name("yt-add-tracks".to_string())
                        .spawn(move || {
                            let res = (|| -> Result<usize, String> {
                                let pid = match target_id {
                                    Some(id) => id,
                                    None => youtube_account::create_playlist(&new_name)
                                        .map_err(|e| e.message)?,
                                };
                                youtube_account::add_tracks(&pid, &vids).map_err(|e| e.message)
                            })();
                            glib::idle_add_once(move || {
                                let mut w = done;
                                if let Some(f) = w.0.take() {
                                    f(res);
                                }
                            });
                        });
                }
                _ => {}
            }
        });
    }

    load_source(0);
    dialog.present(ctx.window().as_ref());
}
