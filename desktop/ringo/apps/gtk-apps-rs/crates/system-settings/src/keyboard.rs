//! Keyboard repeat settings and live-editable Ringo keyboard shortcuts
//! (`~/.config/ringo/keybindings.json`, reloaded automatically by `ringo-shell`).

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use ringo_common::keybindings::{
    canonicalize_accel, format_accel_display, format_bindings_display, normalize_key_name,
    KeybindingsConfig, BUILTIN_SHORTCUTS, SHORTCUT_CATEGORIES,
};

use crate::helpers;

const KEYBOARD_SCHEMA: &str = "org.gnome.desktop.peripherals.keyboard";
const CUSTOM_CATEGORY: &str = "カスタム";

fn gdk_key_to_canonical(key: gdk::Key) -> Option<String> {
    let name = key.name()?;
    normalize_key_name(name.as_str())
}

fn is_standalone_modifier(key: gdk::Key) -> bool {
    matches!(
        key,
        gdk::Key::Shift_L
            | gdk::Key::Shift_R
            | gdk::Key::Control_L
            | gdk::Key::Control_R
            | gdk::Key::Alt_L
            | gdk::Key::Alt_R
            | gdk::Key::Super_L
            | gdk::Key::Super_R
            | gdk::Key::Meta_L
            | gdk::Key::Meta_R
            | gdk::Key::Hyper_L
            | gdk::Key::Hyper_R
            | gdk::Key::Caps_Lock
            | gdk::Key::Num_Lock
            | gdk::Key::ISO_Level3_Shift
            | gdk::Key::Mode_switch
            | gdk::Key::Zenkaku_Hankaku
            | gdk::Key::Muhenkan
            | gdk::Key::Henkan
            | gdk::Key::Hiragana_Katakana
    )
}

fn is_unmodified_allowed(key_name: &str) -> bool {
    key_name == "Print"
        || (key_name.starts_with('F')
            && key_name[1..]
                .parse::<u8>()
                .is_ok_and(|n| (1..=12).contains(&n)))
}

fn save_or_show_error(anchor: &gtk::Widget, cfg: &KeybindingsConfig) -> bool {
    if let Err(err) = cfg.save() {
        helpers::show_error_for(
            anchor,
            "ショートカットの保存に失敗しました",
            &format!("keybindings.json へ書き込めませんでした: {err}"),
        );
        return false;
    }
    true
}

/// Opens a modal key-capture dialog that reads a key chord, checks conflicts, and
/// invokes `on_commit(Some(bindings), conflict_to_clear)` or `on_commit(Some(vec![]), None)`
/// when disabled.
fn open_capture_dialog<F>(
    anchor: &gtk::Widget,
    title: &str,
    current_display: &str,
    cfg_ref: &Rc<RefCell<KeybindingsConfig>>,
    ignore_id: Option<String>,
    on_commit: F,
) where
    F: Fn(Vec<String>, Option<(String, String)>) + 'static,
{
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(420)
        .build();

    let header = adw::HeaderBar::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(16);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);

    let desc = gtk::Label::new(Some(
        "新しいキーの組み合わせを押してください。\nEsc でキャンセル、BackSpace で無効化できます。",
    ));
    desc.set_justify(gtk::Justification::Center);
    desc.set_wrap(true);
    desc.add_css_class("dimmed");
    body.append(&desc);

    let capture_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    capture_box.add_css_class("shortcut-capture-box");
    capture_box.set_halign(gtk::Align::Fill);

    let preview = gtk::Label::new(Some(current_display));
    preview.add_css_class("title-3");
    preview.set_wrap(true);
    capture_box.append(&preview);
    body.append(&capture_box);

    let status = gtk::Label::new(Some("キー入力を待機中…"));
    status.set_wrap(true);
    status.set_justify(gtk::Justification::Center);
    status.add_css_class("caption");
    body.append(&status);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);

    let disable_btn = gtk::Button::with_label("無効化");
    let cancel_btn = gtk::Button::with_label("キャンセル");
    let replace_btn = gtk::Button::with_label("置き換えて設定");
    replace_btn.add_css_class("suggested-action");
    replace_btn.set_visible(false);

    btn_row.append(&disable_btn);
    btn_row.append(&cancel_btn);
    btn_row.append(&replace_btn);
    body.append(&btn_row);

    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let on_commit = Rc::new(on_commit);
    let pending: Rc<RefCell<Option<(String, String, String)>>> = Rc::new(RefCell::new(None));

    {
        let dlg = dialog.clone();
        cancel_btn.connect_clicked(move |_| {
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let cb = Rc::clone(&on_commit);
        disable_btn.connect_clicked(move |_| {
            cb(Vec::new(), None);
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let cb = Rc::clone(&on_commit);
        let pend = Rc::clone(&pending);
        replace_btn.connect_clicked(move |_| {
            if let Some((accel, conflict_id, _)) = pend.borrow_mut().take() {
                let norm = accel.clone();
                cb(vec![accel], Some((conflict_id, norm)));
                dlg.close();
            }
        });
    }

    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let dlg = dialog.clone();
        let cb = Rc::clone(&on_commit);
        let cfg_k = Rc::clone(cfg_ref);
        let ignore_k = ignore_id.clone();
        let preview_k = preview.clone();
        let status_k = status.clone();
        let replace_k = replace_btn.clone();
        let pend_k = Rc::clone(&pending);

        key_ctrl.connect_key_pressed(move |_, key, _, state| {
            if is_standalone_modifier(key) {
                return gtk::glib::Propagation::Stop;
            }
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            let alt = state.contains(gdk::ModifierType::ALT_MASK);
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            let super_key = state.contains(gdk::ModifierType::SUPER_MASK)
                || state.contains(gdk::ModifierType::META_MASK);

            if !ctrl && !alt && !shift && !super_key {
                if key == gdk::Key::Escape {
                    dlg.close();
                    return gtk::glib::Propagation::Stop;
                }
                if key == gdk::Key::BackSpace {
                    cb(Vec::new(), None);
                    dlg.close();
                    return gtk::glib::Propagation::Stop;
                }
            }

            let Some(key_name) = gdk_key_to_canonical(key) else {
                status_k.set_text("このキーはサポートされていません");
                replace_k.set_visible(false);
                *pend_k.borrow_mut() = None;
                return gtk::glib::Propagation::Stop;
            };

            if !ctrl && !alt && !super_key && !is_unmodified_allowed(&key_name) {
                preview_k.set_text(&format_accel_display(&key_name));
                status_k.set_text("Super・Ctrl・Alt のいずれかと組み合わせてください");
                replace_k.set_visible(false);
                *pend_k.borrow_mut() = None;
                return gtk::glib::Propagation::Stop;
            }

            let Some(accel) = canonicalize_accel(ctrl, alt, shift, super_key, &key_name) else {
                return gtk::glib::Propagation::Stop;
            };
            let display = format_accel_display(&accel);
            preview_k.set_text(&display);

            let conflict = cfg_k.borrow().find_conflict(&accel, ignore_k.as_deref());
            if let Some((cid, clabel)) = conflict {
                status_k.set_text(&format!("「{clabel}」に割り当て済みです"));
                replace_k.set_visible(true);
                *pend_k.borrow_mut() = Some((accel, cid, clabel));
            } else {
                cb(vec![accel], None);
                dlg.close();
            }
            gtk::glib::Propagation::Stop
        });
    }
    dialog.add_controller(key_ctrl);
    dialog.present(Some(anchor));
}

fn open_command_dialog<F>(anchor: &gtk::Widget, title: &str, current_cmd: &str, on_save: F)
where
    F: Fn(String) + 'static,
{
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(440)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(14);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);

    let entry = gtk::Entry::new();
    entry.set_text(current_cmd);
    entry.set_placeholder_text(Some("例: ringo-terminal -e btop"));
    body.append(&entry);

    let hint = gtk::Label::new(Some("空欄で保存すると既定のコマンドに戻ります。"));
    hint.set_xalign(0.0);
    hint.add_css_class("caption");
    hint.add_css_class("dimmed");
    body.append(&hint);

    let btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btns.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("キャンセル");
    let save = gtk::Button::with_label("保存");
    save.add_css_class("suggested-action");
    btns.append(&cancel);
    btns.append(&save);
    body.append(&btns);

    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let on_save = Rc::new(on_save);
    {
        let dlg = dialog.clone();
        cancel.connect_clicked(move |_| {
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let entry_s = entry.clone();
        let cb = Rc::clone(&on_save);
        save.connect_clicked(move |_| {
            cb(entry_s.text().to_string());
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let cb = Rc::clone(&on_save);
        entry.connect_activate(move |e| {
            cb(e.text().to_string());
            dlg.close();
        });
    }
    dialog.present(Some(anchor));
    entry.grab_focus();
}

fn open_custom_dialog<F>(
    anchor: &gtk::Widget,
    title: &str,
    existing_id: Option<String>,
    init_label: &str,
    init_cmd: &str,
    init_bindings: Vec<String>,
    cfg_ref: &Rc<RefCell<KeybindingsConfig>>,
    on_done: F,
) where
    F: Fn(String, String, Vec<String>, Option<(String, String)>) + 'static,
{
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(460)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(14);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);

    let name_lbl = gtk::Label::new(Some("名前"));
    name_lbl.set_xalign(0.0);
    let name_entry = gtk::Entry::new();
    name_entry.set_text(init_label);
    name_entry.set_placeholder_text(Some("例: システムモニター"));
    body.append(&name_lbl);
    body.append(&name_entry);

    let cmd_lbl = gtk::Label::new(Some("コマンド"));
    cmd_lbl.set_xalign(0.0);
    let cmd_entry = gtk::Entry::new();
    cmd_entry.set_text(init_cmd);
    cmd_entry.set_placeholder_text(Some("例: ringo-terminal -e htop"));
    body.append(&cmd_lbl);
    body.append(&cmd_entry);

    let key_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let key_lbl = gtk::Label::new(Some("ショートカットキー"));
    key_lbl.set_xalign(0.0);
    key_lbl.set_hexpand(true);

    let selected_bindings = Rc::new(RefCell::new(init_bindings.clone()));
    let selected_conflict: Rc<RefCell<Option<(String, String)>>> = Rc::new(RefCell::new(None));

    let key_btn = gtk::Button::with_label(&format_bindings_display(&init_bindings));
    key_btn.add_css_class("shortcut-key-pill");
    if init_bindings.is_empty() {
        key_btn.add_css_class("is-disabled");
    }
    key_row.append(&key_lbl);
    key_row.append(&key_btn);
    body.append(&key_row);

    let err_lbl = gtk::Label::new(Some(""));
    err_lbl.set_xalign(0.0);
    err_lbl.add_css_class("error");
    err_lbl.set_visible(false);
    body.append(&err_lbl);

    {
        let btn_c = key_btn.clone();
        let sb = Rc::clone(&selected_bindings);
        let sc = Rc::clone(&selected_conflict);
        let cfg_c = Rc::clone(cfg_ref);
        let ig = existing_id.clone();
        key_btn.connect_clicked(move |w| {
            let cur_disp = format_bindings_display(&sb.borrow());
            let btn_u = btn_c.clone();
            let sb_u = Rc::clone(&sb);
            let sc_u = Rc::clone(&sc);
            open_capture_dialog(
                w.upcast_ref(),
                "ショートカットキーを入力",
                &cur_disp,
                &cfg_c,
                ig.clone(),
                move |binds, conflict| {
                    btn_u.set_label(&format_bindings_display(&binds));
                    if binds.is_empty() {
                        btn_u.add_css_class("is-disabled");
                    } else {
                        btn_u.remove_css_class("is-disabled");
                    }
                    *sb_u.borrow_mut() = binds;
                    *sc_u.borrow_mut() = conflict;
                },
            );
        });
    }

    let btns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btns.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("キャンセル");
    let save = gtk::Button::with_label("保存");
    save.add_css_class("suggested-action");
    btns.append(&cancel);
    btns.append(&save);
    body.append(&btns);

    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    {
        let dlg = dialog.clone();
        cancel.connect_clicked(move |_| {
            dlg.close();
        });
    }
    {
        let dlg = dialog.clone();
        let ne = name_entry.clone();
        let ce = cmd_entry.clone();
        let sb = Rc::clone(&selected_bindings);
        let sc = Rc::clone(&selected_conflict);
        let err = err_lbl.clone();
        save.connect_clicked(move |_| {
            let name = ne.text().trim().to_string();
            let cmd = ce.text().trim().to_string();
            if name.is_empty() || cmd.is_empty() {
                err.set_text("名前とコマンドを入力してください");
                err.set_visible(true);
                return;
            }
            on_done(name, cmd, sb.borrow().clone(), sc.borrow().clone());
            dlg.close();
        });
    }

    dialog.present(Some(anchor));
    name_entry.grab_focus();
}

fn build_input_group(root: &gtk::Box) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("入力")
        .description("キーボード配列は即座に反映されます。連続入力の数値は互換設定です（Ringo シェルでは 250 ms / 秒間 35 回で固定）")
        .build();

    let layout_row = crate::system::build_keyboard_layout_row(root);
    if layout_row.is_sensitive() {
        layout_row.set_subtitle("変更は即座に反映されます");
    }
    group.add(&layout_row);

    if let Some(settings) = helpers::try_settings(KEYBOARD_SCHEMA) {
        let repeat_row = adw::SwitchRow::builder()
            .title("押しっぱなしで連続入力")
            .build();
        settings.bind("repeat", &repeat_row, "active").build();
        group.add(&repeat_row);

        let delay_adj = gtk::Adjustment::new(
            settings.uint("delay") as f64,
            100.0,
            2000.0,
            50.0,
            200.0,
            0.0,
        );
        let delay_row = adw::SpinRow::builder()
            .title("連続入力が始まるまで")
            .subtitle("ミリ秒")
            .adjustment(&delay_adj)
            .digits(0)
            .build();
        settings
            .bind("delay", &delay_row, "value")
            .mapping(|v, _| v.get::<u32>().map(|n| (n as f64).to_value()))
            .set_mapping(|v, _| {
                v.get::<f64>()
                    .ok()
                    .map(|n| (n.round().max(0.0) as u32).to_variant())
            })
            .build();
        group.add(&delay_row);

        let interval_adj = gtk::Adjustment::new(
            settings.uint("repeat-interval") as f64,
            10.0,
            200.0,
            5.0,
            20.0,
            0.0,
        );
        let interval_row = adw::SpinRow::builder()
            .title("連続入力の速さ")
            .subtitle("ミリ秒。小さいほど速い")
            .adjustment(&interval_adj)
            .digits(0)
            .build();
        settings
            .bind("repeat-interval", &interval_row, "value")
            .mapping(|v, _| v.get::<u32>().map(|n| (n as f64).to_value()))
            .set_mapping(|v, _| {
                v.get::<f64>()
                    .ok()
                    .map(|n| (n.round().max(0.0) as u32).to_variant())
            })
            .build();
        group.add(&interval_row);
    }

    group
}

pub fn build_keyboard_page() -> gtk::Box {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page = adw::PreferencesPage::new();

    page.add(&build_input_group(&outer));

    let cfg = Rc::new(RefCell::new(KeybindingsConfig::load()));

    // --- Shortcut Controls Header ---
    let ctrl_group = adw::PreferencesGroup::builder()
        .title("キーボードショートカット")
        .description("キーのボタンをクリックして変更できます。変更は即座に Ringo シェルへ反映されます。")
        .build();

    let ctrl_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);

    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("操作名・キー・コマンドで検索…"));
    search.set_hexpand(true);
    top_row.append(&search);

    let mut cat_items: Vec<&str> = Vec::with_capacity(SHORTCUT_CATEGORIES.len() + 2);
    cat_items.push("すべて");
    cat_items.extend_from_slice(SHORTCUT_CATEGORIES);
    cat_items.push(CUSTOM_CATEGORY);
    let cat_model = gtk::StringList::new(&cat_items);
    let cat_dropdown = gtk::DropDown::new(Some(cat_model), None::<gtk::Expression>);
    top_row.append(&cat_dropdown);
    ctrl_box.append(&top_row);

    let action_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    action_row.set_halign(gtk::Align::End);
    let add_btn = gtk::Button::with_label("カスタムを追加");
    add_btn.set_icon_name("list-add-symbolic");
    let reset_all_btn = gtk::Button::with_label("すべて初期値に戻す");
    reset_all_btn.add_css_class("destructive-action");
    action_row.append(&add_btn);
    action_row.append(&reset_all_btn);
    ctrl_box.append(&action_row);

    ctrl_group.add(&ctrl_box);
    page.add(&ctrl_group);

    let groups_container = gtk::Box::new(gtk::Orientation::Vertical, 18);
    groups_container.set_margin_top(6);
    groups_container.set_margin_bottom(24);
    let wrap_group = adw::PreferencesGroup::new();
    wrap_group.add(&groups_container);
    page.add(&wrap_group);

    let search_state = Rc::new(RefCell::new(String::new()));
    let cat_state = Rc::new(RefCell::new("すべて".to_string()));

    type RebuildFn = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let rebuild_slot: RebuildFn = Rc::new(RefCell::new(None));

    let rebuild: Rc<dyn Fn()> = {
        let container = groups_container.clone();
        let cfg_r = Rc::clone(&cfg);
        let search_r = Rc::clone(&search_state);
        let cat_r = Rc::clone(&cat_state);
        let slot_r = Rc::clone(&rebuild_slot);
        let anchor_r = outer.clone();

        Rc::new(move || {
            while let Some(c) = container.first_child() {
                container.remove(&c);
            }
            let query = helpers::normalize_search(search_r.borrow().trim());
            let selected_cat = cat_r.borrow().clone();
            let snapshot = cfg_r.borrow().clone();
            let mut total_shown = 0usize;

            for &cat in SHORTCUT_CATEGORIES {
                if selected_cat != "すべて" && selected_cat != cat {
                    continue;
                }
                let group = adw::PreferencesGroup::builder().title(cat).build();
                let mut group_count = 0usize;

                for def in BUILTIN_SHORTCUTS.iter().filter(|d| d.category == cat) {
                    let binds = snapshot.effective_bindings(def.id);
                    let key_disp = format_bindings_display(&binds);
                    let cmd_opt = snapshot.effective_command(def.id);
                    let modified = snapshot.is_modified(def.id);

                    if !query.is_empty() {
                        let hay = helpers::normalize_search(&format!(
                            "{} {} {} {}",
                            def.category,
                            def.label,
                            key_disp,
                            cmd_opt.as_deref().unwrap_or("")
                        ));
                        if !hay.contains(&query) {
                            continue;
                        }
                    }

                    let mut subtitle_parts = Vec::new();
                    if let Some(cmd) = &cmd_opt {
                        subtitle_parts.push(cmd.clone());
                    }
                    if modified {
                        subtitle_parts.push("変更済み".to_string());
                    }
                    let row = adw::ActionRow::builder().title(def.label).build();
                    if !subtitle_parts.is_empty() {
                        row.set_subtitle(&subtitle_parts.join("  ·  "));
                    }

                    let key_btn = gtk::Button::with_label(&key_disp);
                    key_btn.set_valign(gtk::Align::Center);
                    key_btn.add_css_class("shortcut-key-pill");
                    if binds.is_empty() {
                        key_btn.add_css_class("is-disabled");
                    }
                    {
                        let id = def.id.to_string();
                        let label = def.label.to_string();
                        let cur_disp = key_disp.clone();
                        let cfg_u = Rc::clone(&cfg_r);
                        let slot_u = Rc::clone(&slot_r);
                        let anc = anchor_r.clone();
                        key_btn.connect_clicked(move |w| {
                            let id_cb = id.clone();
                            let cfg_cb = Rc::clone(&cfg_u);
                            let slot_cb = Rc::clone(&slot_u);
                            let anc_cb = anc.clone();
                            open_capture_dialog(
                                w.upcast_ref(),
                                &label,
                                &cur_disp,
                                &cfg_u,
                                Some(id.clone()),
                                move |new_binds, conflict| {
                                    {
                                        let mut c = cfg_cb.borrow_mut();
                                        if let Some((cid, accel)) = conflict {
                                            c.remove_accel_from(&cid, &accel);
                                        }
                                        c.set_bindings(&id_cb, new_binds);
                                        save_or_show_error(anc_cb.upcast_ref(), &c);
                                    }
                                    if let Some(f) = slot_cb.borrow().as_ref() {
                                        f();
                                    }
                                },
                            );
                        });
                    }
                    row.add_suffix(&key_btn);

                    if def.default_command.is_some() {
                        let cmd_btn = gtk::Button::from_icon_name("document-edit-symbolic");
                        cmd_btn.set_valign(gtk::Align::Center);
                        cmd_btn.set_tooltip_text(Some("コマンドを編集"));
                        cmd_btn.add_css_class("flat");
                        let id = def.id.to_string();
                        let label = def.label.to_string();
                        let cur_cmd = cmd_opt.clone().unwrap_or_default();
                        let cfg_u = Rc::clone(&cfg_r);
                        let slot_u = Rc::clone(&slot_r);
                        let anc = anchor_r.clone();
                        cmd_btn.connect_clicked(move |w| {
                            let id_cb = id.clone();
                            let cfg_cb = Rc::clone(&cfg_u);
                            let slot_cb = Rc::clone(&slot_u);
                            let anc_cb = anc.clone();
                            open_command_dialog(
                                w.upcast_ref(),
                                &format!("{label} — コマンド"),
                                &cur_cmd,
                                move |new_cmd| {
                                    {
                                        let mut c = cfg_cb.borrow_mut();
                                        c.set_command(&id_cb, new_cmd);
                                        save_or_show_error(anc_cb.upcast_ref(), &c);
                                    }
                                    if let Some(f) = slot_cb.borrow().as_ref() {
                                        f();
                                    }
                                },
                            );
                        });
                        row.add_suffix(&cmd_btn);
                    }

                    if modified {
                        let reset_btn = gtk::Button::from_icon_name("edit-undo-symbolic");
                        reset_btn.set_valign(gtk::Align::Center);
                        reset_btn.set_tooltip_text(Some("初期値に戻す"));
                        reset_btn.add_css_class("flat");
                        let id = def.id.to_string();
                        let cfg_u = Rc::clone(&cfg_r);
                        let slot_u = Rc::clone(&slot_r);
                        let anc = anchor_r.clone();
                        reset_btn.connect_clicked(move |_| {
                            {
                                let mut c = cfg_u.borrow_mut();
                                c.reset_id(&id);
                                save_or_show_error(anc.upcast_ref(), &c);
                            }
                            if let Some(f) = slot_u.borrow().as_ref() {
                                f();
                            }
                        });
                        row.add_suffix(&reset_btn);
                    }

                    group.add(&row);
                    group_count += 1;
                    total_shown += 1;
                }

                if group_count > 0 {
                    container.append(&group);
                }
            }

            if selected_cat == "すべて" || selected_cat == CUSTOM_CATEGORY {
                let cgroup = adw::PreferencesGroup::builder()
                    .title(CUSTOM_CATEGORY)
                    .build();
                let mut ccount = 0usize;
                for item in &snapshot.custom {
                    let key_disp = format_bindings_display(&item.bindings);
                    if !query.is_empty() {
                        let hay = helpers::normalize_search(&format!(
                            "{CUSTOM_CATEGORY} {} {} {}",
                            item.label, key_disp, item.command
                        ));
                        if !hay.contains(&query) {
                            continue;
                        }
                    }
                    let row = adw::ActionRow::builder()
                        .title(&item.label)
                        .subtitle(&item.command)
                        .build();

                    let key_btn = gtk::Button::with_label(&key_disp);
                    key_btn.set_valign(gtk::Align::Center);
                    key_btn.add_css_class("shortcut-key-pill");
                    if item.bindings.is_empty() {
                        key_btn.add_css_class("is-disabled");
                    }
                    {
                        let id = item.id.clone();
                        let label = item.label.clone();
                        let cur_disp = key_disp.clone();
                        let cfg_u = Rc::clone(&cfg_r);
                        let slot_u = Rc::clone(&slot_r);
                        let anc = anchor_r.clone();
                        key_btn.connect_clicked(move |w| {
                            let id_cb = id.clone();
                            let cfg_cb = Rc::clone(&cfg_u);
                            let slot_cb = Rc::clone(&slot_u);
                            let anc_cb = anc.clone();
                            open_capture_dialog(
                                w.upcast_ref(),
                                &label,
                                &cur_disp,
                                &cfg_u,
                                Some(id.clone()),
                                move |new_binds, conflict| {
                                    {
                                        let mut c = cfg_cb.borrow_mut();
                                        if let Some((cid, accel)) = conflict {
                                            c.remove_accel_from(&cid, &accel);
                                        }
                                        c.set_bindings(&id_cb, new_binds);
                                        save_or_show_error(anc_cb.upcast_ref(), &c);
                                    }
                                    if let Some(f) = slot_cb.borrow().as_ref() {
                                        f();
                                    }
                                },
                            );
                        });
                    }
                    row.add_suffix(&key_btn);

                    let edit_btn = gtk::Button::from_icon_name("document-edit-symbolic");
                    edit_btn.set_valign(gtk::Align::Center);
                    edit_btn.set_tooltip_text(Some("カスタムショートカットを編集"));
                    edit_btn.add_css_class("flat");
                    {
                        let item_c = item.clone();
                        let cfg_u = Rc::clone(&cfg_r);
                        let slot_u = Rc::clone(&slot_r);
                        let anc = anchor_r.clone();
                        edit_btn.connect_clicked(move |w| {
                            let id_cb = item_c.id.clone();
                            let cfg_cb = Rc::clone(&cfg_u);
                            let slot_cb = Rc::clone(&slot_u);
                            let anc_cb = anc.clone();
                            open_custom_dialog(
                                w.upcast_ref(),
                                "カスタムショートカットを編集",
                                Some(item_c.id.clone()),
                                &item_c.label,
                                &item_c.command,
                                item_c.bindings.clone(),
                                &cfg_u,
                                move |name, cmd, binds, conflict| {
                                    {
                                        let mut c = cfg_cb.borrow_mut();
                                        if let Some((cid, accel)) = conflict {
                                            c.remove_accel_from(&cid, &accel);
                                        }
                                        c.update_custom(&id_cb, name, cmd, binds);
                                        save_or_show_error(anc_cb.upcast_ref(), &c);
                                    }
                                    if let Some(f) = slot_cb.borrow().as_ref() {
                                        f();
                                    }
                                },
                            );
                        });
                    }
                    row.add_suffix(&edit_btn);

                    let del_btn = gtk::Button::from_icon_name("user-trash-symbolic");
                    del_btn.set_valign(gtk::Align::Center);
                    del_btn.set_tooltip_text(Some("削除"));
                    del_btn.add_css_class("flat");
                    {
                        let id = item.id.clone();
                        let cfg_u = Rc::clone(&cfg_r);
                        let slot_u = Rc::clone(&slot_r);
                        let anc = anchor_r.clone();
                        del_btn.connect_clicked(move |_| {
                            {
                                let mut c = cfg_u.borrow_mut();
                                c.remove_custom(&id);
                                save_or_show_error(anc.upcast_ref(), &c);
                            }
                            if let Some(f) = slot_u.borrow().as_ref() {
                                f();
                            }
                        });
                    }
                    row.add_suffix(&del_btn);

                    cgroup.add(&row);
                    ccount += 1;
                    total_shown += 1;
                }
                if ccount > 0 {
                    container.append(&cgroup);
                }
            }

            if total_shown == 0 {
                let empty = adw::StatusPage::builder()
                    .icon_name("edit-find-symbolic")
                    .title("一致するショートカットがありません")
                    .build();
                container.append(&empty);
            }
        })
    };

    *rebuild_slot.borrow_mut() = Some(Rc::clone(&rebuild));
    rebuild();

    {
        let sr = Rc::clone(&search_state);
        let rb = Rc::clone(&rebuild);
        search.connect_search_changed(move |entry| {
            *sr.borrow_mut() = entry.text().to_string();
            rb();
        });
    }
    {
        let cr = Rc::clone(&cat_state);
        let rb = Rc::clone(&rebuild);
        cat_dropdown.connect_selected_notify(move |dd| {
            if let Some(item) = dd
                .selected_item()
                .and_then(|o| o.downcast::<gtk::StringObject>().ok())
            {
                *cr.borrow_mut() = item.string().to_string();
                rb();
            }
        });
    }
    {
        let cfg_a = Rc::clone(&cfg);
        let rb = Rc::clone(&rebuild);
        let anc = outer.clone();
        add_btn.connect_clicked(move |w| {
            let cfg_cb = Rc::clone(&cfg_a);
            let rb_cb = Rc::clone(&rb);
            let anc_cb = anc.clone();
            open_custom_dialog(
                w.upcast_ref(),
                "カスタムショートカットを追加",
                None,
                "",
                "",
                Vec::new(),
                &cfg_a,
                move |name, cmd, binds, conflict| {
                    {
                        let mut c = cfg_cb.borrow_mut();
                        if let Some((cid, accel)) = conflict {
                            c.remove_accel_from(&cid, &accel);
                        }
                        c.add_custom(name, cmd, binds);
                        save_or_show_error(anc_cb.upcast_ref(), &c);
                    }
                    rb_cb();
                },
            );
        });
    }
    {
        let cfg_r = Rc::clone(&cfg);
        let rb = Rc::clone(&rebuild);
        let anc = outer.clone();
        reset_all_btn.connect_clicked(move |w| {
            let alert = adw::AlertDialog::new(
                Some("すべてのショートカットを初期値に戻しますか？"),
                Some("組み込みショートカットの変更を破棄します（カスタムショートカットは保持されます）。"),
            );
            alert.add_response("cancel", "キャンセル");
            alert.add_response("reset", "初期値に戻す");
            alert.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            alert.set_close_response("cancel");
            let cfg_cb = Rc::clone(&cfg_r);
            let rb_cb = Rc::clone(&rb);
            let anc_cb = anc.clone();
            alert.connect_response(None, move |_, resp| {
                if resp == "reset" {
                    {
                        let mut c = cfg_cb.borrow_mut();
                        c.reset_all();
                        save_or_show_error(anc_cb.upcast_ref(), &c);
                    }
                    rb_cb();
                }
            });
            alert.present(Some(w));
        });
    }

    outer.append(&page);
    outer
}
