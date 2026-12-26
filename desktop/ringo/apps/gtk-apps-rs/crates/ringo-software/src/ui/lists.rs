//! Installed apps page, Updates page, and Instant Search results page.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;

use crate::appstream;
use crate::model::{AppEntry, InstallScope, InstalledApp};
use crate::ui::widgets::{
    make_action_button, make_app_icon, make_section_header, make_visual_preview_card_responsive,
};
use crate::ui::StoreController;

// ============================================================================
// Installed Apps Page
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstalledFilter {
    All,
    User,
    System,
    NixosDeclared,
}

pub fn build_installed_page(ctrl: &Rc<StoreController>) -> gtk::Widget {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(1040);
    clamp.set_tightening_threshold(740);

    let root = app_common::make_box(true, 12, "");
    root.set_margin_start(28);
    root.set_margin_end(28);
    root.set_margin_top(2);
    root.set_margin_bottom(36);

    let snap = ctrl.catalog.borrow();
    let mut items: Vec<InstalledApp> = snap.installed.values().cloned().collect();
    items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    let user_cnt = items.iter().filter(|i| i.scope == InstallScope::User).count();
    let sys_cnt = items.iter().filter(|i| i.scope == InstallScope::System).count();
    let nix_cnt = items
        .iter()
        .filter(|i| snap.nixos_declared.contains(&i.id))
        .count();
    drop(snap);

    let head = app_common::make_box(true, 2, "");
    head.append(&app_common::make_label(
        "インストール済み",
        "app-store-large-title",
        false,
        false,
        false,
    ));
    head.append(&app_common::make_label(
        &format!(
            "合計 {} 件 · ユーザー {} 件 · システム {} 件 · NixOS 宣言済み {} 件",
            items.len(),
            user_cnt,
            sys_cnt,
            nix_cnt
        ),
        "app-store-page-subtitle",
        false,
        false,
        true,
    ));
    root.append(&head);

    // Filter pills
    let filter_bar = app_common::make_box(false, 8, "");
    let active_filter = Rc::new(Cell::new(InstalledFilter::All));
    let filter_btns: Rc<RefCell<Vec<gtk::Button>>> = Rc::new(RefCell::new(Vec::new()));
    let list_box = app_common::make_box(true, 2, "");
    let items_rc = Rc::new(items);

    let render: Rc<dyn Fn()> = {
        let items_rc = Rc::clone(&items_rc);
        let active_filter = Rc::clone(&active_filter);
        let list_box = list_box.clone();
        let ctrl_c = Rc::clone(ctrl);
        Rc::new(move || {
            app_common::clear_box(&list_box);
            let snap = ctrl_c.catalog.borrow();
            let filtered: Vec<&InstalledApp> = items_rc
                .iter()
                .filter(|i| match active_filter.get() {
                    InstalledFilter::All => true,
                    InstalledFilter::User => i.scope == InstallScope::User,
                    InstalledFilter::System => i.scope == InstallScope::System,
                    InstalledFilter::NixosDeclared => snap.nixos_declared.contains(&i.id),
                })
                .collect();

            if filtered.is_empty() {
                let card = app_common::make_box(true, 8, "app-store-status-card");
                card.set_margin_top(12);
                let l = app_common::make_label(
                    "該当するインストール済みアプリがありません",
                    "app-store-page-subtitle",
                    false,
                    false,
                    false,
                );
                l.set_halign(gtk::Align::Center);
                card.append(&l);
                list_box.append(&card);
                return;
            }

            let card = app_common::make_box(true, 0, "app-store-list-card");
            for (idx, inst) in filtered.into_iter().enumerate() {
                if idx > 0 {
                    card.append(&app_common::make_box(false, 0, "app-store-list-sep"));
                }
                let entry = snap.get(&inst.id).cloned().unwrap_or_else(|| AppEntry {
                    id: inst.id.clone(),
                    name: if inst.name.is_empty() {
                        inst.id.clone()
                    } else {
                        inst.name.clone()
                    },
                    summary: inst.origin.clone(),
                    remote: inst.origin.clone(),
                    stock_icon: Some(inst.id.clone()),
                    ..Default::default()
                });
                let is_nix = snap.nixos_declared.contains(&inst.id);
                let row = build_installed_row(&entry, inst, is_nix, &ctrl_c);
                card.append(&row);
            }
            list_box.append(&card);
        })
    };

    for (idx, (label, mode)) in [
        ("すべて", InstalledFilter::All),
        ("ユーザー", InstalledFilter::User),
        ("システム", InstalledFilter::System),
        ("NixOS 宣言済み", InstalledFilter::NixosDeclared),
    ]
    .into_iter()
    .enumerate()
    {
        let b = gtk::Button::with_label(label);
        b.add_css_class("app-store-filter-pill");
        if idx == 0 {
            b.add_css_class("active-pill");
        }
        filter_bar.append(&b);
        filter_btns.borrow_mut().push(b.clone());

        let active_filter = Rc::clone(&active_filter);
        let filter_btns = Rc::clone(&filter_btns);
        let render = Rc::clone(&render);
        b.connect_clicked(move |_| {
            active_filter.set(mode);
            for (i, btn) in filter_btns.borrow().iter().enumerate() {
                if i == idx {
                    btn.add_css_class("active-pill");
                } else {
                    btn.remove_css_class("active-pill");
                }
            }
            render();
        });
    }

    root.append(&filter_bar);
    root.append(&list_box);
    render();

    clamp.set_child(Some(&root));
    scroll.set_child(Some(&clamp));
    scroll.upcast()
}

fn build_installed_row(
    entry: &AppEntry,
    inst: &InstalledApp,
    is_nixos: bool,
    ctrl: &Rc<StoreController>,
) -> gtk::Box {
    let row = app_common::make_box(false, 14, "app-store-list-row");
    row.set_valign(gtk::Align::Center);

    let icon = make_app_icon(entry, 48);
    row.append(&icon);

    let meta = app_common::make_box(true, 3, "");
    meta.set_hexpand(true);
    meta.set_valign(gtk::Align::Center);

    let title_row = app_common::make_box(false, 6, "");
    title_row.set_valign(gtk::Align::Center);
    let name_lbl = app_common::make_label(
        &entry.name,
        "app-store-lockup-title",
        false,
        false,
        true,
    );
    name_lbl.set_width_chars(6);
    title_row.append(&name_lbl);
    if entry.verified {
        let v = gtk::Image::from_icon_name("emblem-ok-symbolic");
        v.add_css_class("app-store-verified-icon");
        title_row.append(&v);
    }
    title_row.append(&app_common::make_label(
        inst.scope.label_ja(),
        "app-store-chip",
        false,
        false,
        false,
    ));
    if is_nixos {
        title_row.append(&app_common::make_label(
            "NixOS",
            "app-store-chip nixos-chip",
            false,
            false,
            false,
        ));
    } else {
        let um = app_common::make_label(
            "未宣言",
            "app-store-chip unmanaged-chip",
            false,
            false,
            false,
        );
        um.set_tooltip_text(Some("詳細ページから NixOS 宣言管理へ登録できます"));
        title_row.append(&um);
    }
    meta.append(&title_row);

    let sub = if !entry.summary.is_empty() {
        format!(
            "{} · v{} · {}",
            entry.summary,
            if inst.version.is_empty() {
                &inst.branch
            } else {
                &inst.version
            },
            inst.installed_size
        )
    } else {
        format!("{} · {}", inst.id, inst.installed_size)
    };
    meta.append(&app_common::make_label(
        &sub,
        "app-store-lockup-sub",
        false,
        false,
        true,
    ));

    for target in [icon, meta.clone().upcast::<gtk::Widget>()] {
        let click = gtk::GestureClick::new();
        let app_id = entry.id.clone();
        let ctrl_c = Rc::clone(ctrl);
        click.connect_released(move |_, _, _, _| ctrl_c.open_app_detail(&app_id));
        target.add_controller(click);
    }
    row.append(&meta);

    let busy = ctrl.is_app_busy(&inst.id);
    let open_btn = gtk::Button::with_label(if busy { "処理中…" } else { "開く" });
    open_btn.add_css_class("app-store-get");
    open_btn.set_valign(gtk::Align::Center);
    open_btn.set_sensitive(!busy);
    {
        let id = inst.id.clone();
        let scope = inst.scope;
        let ctrl_c = Rc::clone(ctrl);
        open_btn.connect_clicked(move |_| ctrl_c.launch_app(&id, scope));
    }
    row.append(&open_btn);

    let rm_btn = gtk::Button::from_icon_name("user-trash-symbolic");
    rm_btn.add_css_class("app-store-glass-btn");
    rm_btn.set_valign(gtk::Align::Center);
    rm_btn.set_tooltip_text(Some("アンインストール"));
    rm_btn.set_sensitive(!busy);
    {
        let id = inst.id.clone();
        let name = entry.name.clone();
        let scope = inst.scope;
        let ctrl_c = Rc::clone(ctrl);
        rm_btn.connect_clicked(move |_| ctrl_c.confirm_and_uninstall(id.clone(), name.clone(), scope));
    }
    row.append(&rm_btn);

    row
}

// ============================================================================
// Updates Page
// ============================================================================

pub fn build_updates_page(ctrl: &Rc<StoreController>) -> gtk::Widget {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(1040);
    clamp.set_tightening_threshold(740);

    let root = app_common::make_box(true, 14, "");
    root.set_margin_start(28);
    root.set_margin_end(28);
    root.set_margin_top(2);
    root.set_margin_bottom(36);

    let snap = ctrl.catalog.borrow();
    let app_updates: Vec<_> = snap.pending_app_updates().into_iter().cloned().collect();
    let rt_updates: Vec<_> = snap.pending_runtime_updates().into_iter().cloned().collect();
    let fw_updates = snap.firmware_updates.clone();
    let total_flatpak = app_updates.len() + rt_updates.len();
    drop(snap);

    let head = app_common::make_box(false, 12, "");
    let title_col = app_common::make_box(true, 2, "");
    title_col.set_hexpand(true);
    title_col.append(&app_common::make_label(
        "アップデート",
        "app-store-large-title",
        false,
        false,
        false,
    ));
    let sub_text = if total_flatpak == 0 && fw_updates.is_empty() {
        "すべてのソフトウェアは最新です".to_string()
    } else {
        format!(
            "アプリ {} 件 · ランタイム {} 件のアップデートが利用可能です",
            app_updates.len(),
            rt_updates.len()
        )
    };
    title_col.append(&app_common::make_label(
        &sub_text,
        "app-store-page-subtitle",
        false,
        false,
        true,
    ));
    head.append(&title_col);

    let check_btn = gtk::Button::with_label("更新を確認");
    check_btn.add_css_class("app-store-get");
    check_btn.set_valign(gtk::Align::Center);
    {
        let ctrl_c = Rc::clone(ctrl);
        check_btn.connect_clicked(move |_| ctrl_c.refresh_catalog_from_network());
    }
    head.append(&check_btn);

    if total_flatpak > 0 {
        let all_btn = gtk::Button::with_label("すべてアップデート");
        all_btn.add_css_class("app-store-cta-primary");
        all_btn.set_valign(gtk::Align::Center);
        all_btn.set_sensitive(ctrl.active_task.borrow().is_none());
        let ctrl_c = Rc::clone(ctrl);
        all_btn.connect_clicked(move |_| ctrl_c.start_update_all());
        head.append(&all_btn);
    }
    root.append(&head);

    if total_flatpak == 0 && fw_updates.is_empty() {
        let ok_card = app_common::make_box(true, 10, "app-store-status-card");
        ok_card.set_margin_top(16);
        let icon = gtk::Image::from_icon_name("emblem-ok-symbolic");
        icon.set_pixel_size(52);
        icon.add_css_class("app-store-perm-icon-safe");
        ok_card.append(&icon);
        let l1 = app_common::make_label(
            "すべてのアプリが最新です",
            "app-store-section-title",
            false,
            false,
            false,
        );
        l1.set_halign(gtk::Align::Center);
        ok_card.append(&l1);
        let l2 = app_common::make_label(
            "保留中の Flatpak アップデートはありません。必要に応じて右上の「更新を確認」から Flathub カタログを再同期できます。",
            "app-store-page-subtitle",
            true,
            false,
            false,
        );
        l2.set_halign(gtk::Align::Center);
        ok_card.append(&l2);
        root.append(&ok_card);
    } else {
        if !app_updates.is_empty() {
            root.append(&make_section_header(
                "アプリのアップデート",
                Some(&format!("{} 件", app_updates.len())),
                None,
            ));
            let snap = ctrl.catalog.borrow();
            let card = app_common::make_box(true, 0, "app-store-list-card");
            for (idx, u) in app_updates.iter().enumerate() {
                if idx > 0 {
                    card.append(&app_common::make_box(false, 0, "app-store-list-sep"));
                }
                let entry = snap.get(&u.id).cloned().unwrap_or_else(|| AppEntry {
                    id: u.id.clone(),
                    name: if u.name.is_empty() { u.id.clone() } else { u.name.clone() },
                    remote: u.origin.clone(),
                    stock_icon: Some(u.id.clone()),
                    ..Default::default()
                });
                let old_ver = snap
                    .installed
                    .get(&u.id)
                    .map(|i| i.version.as_str())
                    .unwrap_or("");
                let row = app_common::make_box(false, 14, "app-store-list-row");
                row.set_valign(gtk::Align::Center);

                let icon = make_app_icon(&entry, 48);
                row.append(&icon);

                let meta = app_common::make_box(true, 3, "");
                meta.set_hexpand(true);
                meta.set_valign(gtk::Align::Center);
                meta.append(&app_common::make_label(
                    &entry.name,
                    "app-store-lockup-title",
                    false,
                    false,
                    true,
                ));
                let delta = if !old_ver.is_empty() && !u.new_version.is_empty() {
                    format!("v{old_ver} → v{} · {} · {}", u.new_version, u.download_size, u.scope.label_ja())
                } else {
                    format!("{} · {}", u.download_size, u.scope.label_ja())
                };
                meta.append(&app_common::make_label(
                    &delta,
                    "app-store-lockup-sub",
                    false,
                    false,
                    true,
                ));
                let click = gtk::GestureClick::new();
                let id = entry.id.clone();
                let ctrl_c = Rc::clone(ctrl);
                click.connect_released(move |_, _, _, _| ctrl_c.open_app_detail(&id));
                meta.add_controller(click);
                row.append(&meta);

                let busy = ctrl.is_app_busy(&u.id);
                let btn = gtk::Button::with_label(if busy { "更新中…" } else { "更新" });
                btn.add_css_class("app-store-get");
                btn.set_valign(gtk::Align::Center);
                btn.set_sensitive(!busy);
                let id = u.id.clone();
                let name = entry.name.clone();
                let scope = u.scope;
                let ctrl_c = Rc::clone(ctrl);
                btn.connect_clicked(move |_| ctrl_c.start_update(id.clone(), name.clone(), scope));
                row.append(&btn);
                card.append(&row);
            }
            root.append(&card);
            drop(snap);
        }

        if !rt_updates.is_empty() {
            let exp = gtk::Expander::new(Some(&format!(
                "システムランタイムのアップデート（{} 件）",
                rt_updates.len()
            )));
            exp.set_expanded(ctrl.prefs.borrow().show_runtime_updates);
            exp.set_margin_top(10);
            let rt_box = app_common::make_box(true, 0, "app-store-list-card");
            for (idx, u) in rt_updates.iter().enumerate() {
                if idx > 0 {
                    rt_box.append(&app_common::make_box(false, 0, "app-store-list-sep"));
                }
                let row = app_common::make_box(false, 12, "app-store-list-row");
                row.set_valign(gtk::Align::Center);
                let icon = gtk::Image::from_icon_name("package-x-generic-symbolic");
                icon.set_pixel_size(28);
                row.append(&icon);
                let meta = app_common::make_box(true, 2, "");
                meta.set_hexpand(true);
                meta.set_valign(gtk::Align::Center);
                meta.append(&app_common::make_label(
                    if u.name.is_empty() { &u.id } else { &u.name },
                    "app-store-lockup-title",
                    false,
                    false,
                    true,
                ));
                meta.append(&app_common::make_label(
                    &format!("{} ({}) · {}", u.id, u.branch, u.download_size),
                    "app-store-lockup-sub",
                    false,
                    false,
                    true,
                ));
                row.append(&meta);
                let btn = gtk::Button::with_label("更新");
                btn.add_css_class("app-store-get");
                btn.set_valign(gtk::Align::Center);
                let id = u.id.clone();
                let name = if u.name.is_empty() { u.id.clone() } else { u.name.clone() };
                let scope = u.scope;
                let ctrl_c = Rc::clone(ctrl);
                btn.connect_clicked(move |_| ctrl_c.start_update(id.clone(), name.clone(), scope));
                row.append(&btn);
                rt_box.append(&row);
            }
            exp.set_child(Some(&rt_box));
            root.append(&exp);
        }

        if !fw_updates.is_empty() {
            root.append(&make_section_header(
                "ファームウェアアップデート (fwupd)",
                Some("端末で `fwupdmgr update` を実行して適用できます"),
                None,
            ));
            let fw_card = app_common::make_box(true, 0, "app-store-list-card");
            for (idx, fw) in fw_updates.iter().enumerate() {
                if idx > 0 {
                    fw_card.append(&app_common::make_box(false, 0, "app-store-list-sep"));
                }
                let row = app_common::make_box(false, 12, "app-store-list-row");
                row.set_valign(gtk::Align::Center);
                let icon = gtk::Image::from_icon_name("computer-symbolic");
                icon.set_pixel_size(32);
                row.append(&icon);
                let meta = app_common::make_box(true, 2, "");
                meta.set_hexpand(true);
                meta.set_valign(gtk::Align::Center);
                meta.append(&app_common::make_label(
                    &fw.device_name,
                    "app-store-lockup-title",
                    false,
                    false,
                    true,
                ));
                meta.append(&app_common::make_label(
                    &format!("{} → {} · {}", fw.current_version, fw.new_version, fw.summary),
                    "app-store-lockup-sub",
                    true,
                    false,
                    false,
                ));
                row.append(&meta);
                fw_card.append(&row);
            }
            root.append(&fw_card);
        }
    }

    clamp.set_child(Some(&root));
    scroll.set_child(Some(&clamp));
    scroll.upcast()
}

// ============================================================================
// Instant Search Results Page
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchFilter {
    All,
    Verified,
    Installed,
}

pub fn build_search_page(query: &str, ctrl: &Rc<StoreController>) -> gtk::Widget {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(1100);
    clamp.set_tightening_threshold(760);

    let root = app_common::make_box(true, 12, "");
    root.set_margin_start(28);
    root.set_margin_end(28);
    root.set_margin_top(2);
    root.set_margin_bottom(36);

    let snap = ctrl.catalog.borrow();
    let results: Vec<AppEntry> = appstream::search_apps(&snap.apps, query)
        .into_iter()
        .take(120)
        .cloned()
        .collect();
    drop(snap);

    let head = app_common::make_box(true, 2, "");
    head.append(&app_common::make_label(
        &format!("「{query}」の検索結果"),
        "app-store-large-title",
        true,
        false,
        true,
    ));
    head.append(&app_common::make_label(
        &format!("{} 件見つかりました", results.len()),
        "app-store-page-subtitle",
        false,
        false,
        true,
    ));
    root.append(&head);

    let filter_bar = app_common::make_box(false, 8, "");
    let active_filter = Rc::new(Cell::new(SearchFilter::All));
    let filter_btns: Rc<RefCell<Vec<gtk::Button>>> = Rc::new(RefCell::new(Vec::new()));
    let results_holder = app_common::make_box(true, 10, "");
    let results_rc = Rc::new(results);

    let render: Rc<dyn Fn()> = {
        let results_rc = Rc::clone(&results_rc);
        let active_filter = Rc::clone(&active_filter);
        let results_holder = results_holder.clone();
        let ctrl_c = Rc::clone(ctrl);
        Rc::new(move || {
            app_common::clear_box(&results_holder);
            let snap = ctrl_c.catalog.borrow();
            let filtered: Vec<&AppEntry> = results_rc
                .iter()
                .filter(|a| match active_filter.get() {
                    SearchFilter::All => true,
                    SearchFilter::Verified => a.verified,
                    SearchFilter::Installed => snap.is_installed(&a.id),
                })
                .collect();
            drop(snap);

            if filtered.is_empty() {
                let card = app_common::make_box(true, 8, "app-store-status-card");
                card.set_margin_top(12);
                let icon = gtk::Image::from_icon_name("app-store-search-symbolic");
                icon.set_pixel_size(44);
                card.append(&icon);
                let l = app_common::make_label(
                    "一致するアプリが見つかりませんでした",
                    "app-store-section-title",
                    false,
                    false,
                    false,
                );
                l.set_halign(gtk::Align::Center);
                card.append(&l);
                results_holder.append(&card);
                return;
            }

            // Visual showcase cards for top 3 hits with screenshots (responsive FlowBox)
            let visual_top: Vec<&AppEntry> = filtered
                .iter()
                .copied()
                .filter(|a| a.has_visual_richness())
                .take(3)
                .collect();
            if !visual_top.is_empty() {
                let flow = gtk::FlowBox::new();
                flow.set_selection_mode(gtk::SelectionMode::None);
                flow.set_homogeneous(true);
                flow.set_min_children_per_line(1);
                flow.set_max_children_per_line(3);
                flow.set_column_spacing(14);
                flow.set_row_spacing(14);
                for app in &visual_top {
                    let card = make_visual_preview_card_responsive(app, &ctrl_c);
                    flow.insert(&card, -1);
                }
                results_holder.append(&flow);
            }

            // Clean grouped list card for all matches
            let list_card = app_common::make_box(true, 0, "app-store-list-card");
            list_card.set_margin_top(6);
            for (idx, app) in filtered.iter().take(60).enumerate() {
                if idx > 0 {
                    list_card.append(&app_common::make_box(false, 0, "app-store-list-sep"));
                }
                let row = app_common::make_box(false, 14, "app-store-list-row");
                row.set_valign(gtk::Align::Center);
                let icon = make_app_icon(app, 48);
                row.append(&icon);

                let meta = app_common::make_box(true, 2, "");
                meta.set_hexpand(true);
                meta.set_valign(gtk::Align::Center);
                let tr = app_common::make_box(false, 5, "");
                tr.set_valign(gtk::Align::Center);
                let name_lbl = app_common::make_label(
                    &app.name,
                    "app-store-lockup-title",
                    false,
                    false,
                    true,
                );
                name_lbl.set_width_chars(6);
                tr.append(&name_lbl);
                if app.verified {
                    let v = gtk::Image::from_icon_name("emblem-ok-symbolic");
                    v.add_css_class("app-store-verified-icon");
                    tr.append(&v);
                }
                tr.append(&app_common::make_label(
                    app.primary_category().title(),
                    "app-store-chip",
                    false,
                    false,
                    false,
                ));
                meta.append(&tr);
                meta.append(&app_common::make_label(
                    &app.summary,
                    "app-store-lockup-sub",
                    false,
                    false,
                    true,
                ));

                for target in [icon, meta.clone().upcast::<gtk::Widget>()] {
                    let click = gtk::GestureClick::new();
                    let id = app.id.clone();
                    let ctrl_cc = Rc::clone(&ctrl_c);
                    click.connect_released(move |_, _, _, _| ctrl_cc.open_app_detail(&id));
                    target.add_controller(click);
                }
                row.append(&meta);
                row.append(&make_action_button(app, &ctrl_c, "app-store-get"));
                list_card.append(&row);
            }
            results_holder.append(&list_card);
        })
    };

    for (idx, (label, mode)) in [
        ("すべて", SearchFilter::All),
        ("認証済みのみ", SearchFilter::Verified),
        ("インストール済み", SearchFilter::Installed),
    ]
    .into_iter()
    .enumerate()
    {
        let b = gtk::Button::with_label(label);
        b.add_css_class("app-store-filter-pill");
        if idx == 0 {
            b.add_css_class("active-pill");
        }
        filter_bar.append(&b);
        filter_btns.borrow_mut().push(b.clone());

        let active_filter = Rc::clone(&active_filter);
        let filter_btns = Rc::clone(&filter_btns);
        let render = Rc::clone(&render);
        b.connect_clicked(move |_| {
            active_filter.set(mode);
            for (i, btn) in filter_btns.borrow().iter().enumerate() {
                if i == idx {
                    btn.add_css_class("active-pill");
                } else {
                    btn.remove_css_class("active-pill");
                }
            }
            render();
        });
    }

    root.append(&filter_bar);
    root.append(&results_holder);
    render();

    clamp.set_child(Some(&root));
    scroll.set_child(Some(&clamp));
    scroll.upcast()
}
