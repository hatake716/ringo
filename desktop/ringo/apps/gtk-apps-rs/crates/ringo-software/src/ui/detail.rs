//! macOS App Store-inspired Product Detail Page.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use chrono::{DateTime, Utc};

use crate::flatpak;
use crate::model::{AppEntry, InstallScope, Screenshot};
use crate::ui::widgets::{
    make_app_icon, make_async_picture, make_section_header, open_screenshot_lightbox,
};
use crate::ui::StoreController;

pub fn build_detail_page(app: &AppEntry, ctrl: &Rc<StoreController>) -> gtk::Widget {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(1020);
    clamp.set_tightening_threshold(720);

    let root = app_common::make_box(true, 14, "");
    root.set_margin_start(30);
    root.set_margin_end(30);
    root.set_margin_top(4);
    root.set_margin_bottom(40);

    let snap = ctrl.catalog.borrow();
    let installed = snap.installed.get(&app.id).cloned();
    let pending_update = snap.update_for(&app.id).cloned();
    let is_nixos_declared = snap.nixos_declared.contains(&app.id);
    let declared_source = snap.declared_sources.get(&app.id).copied();
    drop(snap);

    let active_task = ctrl.active_task_for(&app.id);

    // ------------------------------------------------------------ Product Header
    let header = app_common::make_box(false, 22, "");
    header.set_valign(gtk::Align::Start);

    let icon = make_app_icon(app, 116);
    icon.set_valign(gtk::Align::Start);
    header.append(&icon);

    let head_meta = app_common::make_box(true, 5, "");
    head_meta.set_hexpand(true);

    let title = app_common::make_label(&app.name, "app-store-detail-title", true, true, false);
    head_meta.append(&title);

    // Developer + Verified badge
    let dev_row = app_common::make_box(false, 6, "");
    let dev_text = if !app.developer.is_empty() {
        app.developer.clone()
    } else {
        app.id.clone()
    };
    dev_row.append(&app_common::make_label(
        &dev_text,
        "app-store-detail-dev",
        false,
        false,
        true,
    ));
    if app.verified {
        let v_icon = gtk::Image::from_icon_name("emblem-ok-symbolic");
        v_icon.add_css_class("app-store-verified-icon");
        dev_row.append(&v_icon);
        let tip = match app.verification_website {
            Some(ref site) => format!("認証済み ({site})"),
            None => "Flathub 認証済み".to_string(),
        };
        let chip = app_common::make_label(&tip, "app-store-chip", false, false, true);
        dev_row.append(&chip);
    }
    if is_nixos_declared {
        let nx = app_common::make_label("NixOS 宣言済み", "app-store-chip nixos-chip", false, false, false);
        let tip = match declared_source {
            Some(crate::declarative::DeclaredSource::StoreManifest) => {
                "/etc/nixos/flatpak-apps.json で宣言管理されています"
            }
            _ => "/etc/nixos/modules/flatpak.nix で宣言管理されています",
        };
        nx.set_tooltip_text(Some(tip));
        dev_row.append(&nx);
    } else if installed.is_some() {
        let um = app_common::make_label("未宣言", "app-store-chip unmanaged-chip", false, false, false);
        um.set_tooltip_text(Some(
            "命令的に導入された未宣言アプリです。次回の nixos-rebuild 時に削除されないよう宣言管理へ登録できます。",
        ));
        dev_row.append(&um);
    }
    head_meta.append(&dev_row);

    if !app.summary.is_empty() {
        let sum = app_common::make_label(&app.summary, "app-store-detail-summary", true, false, false);
        sum.set_margin_top(2);
        head_meta.append(&sum);
    }

    // Action Buttons Row
    let actions = app_common::make_box(false, 10, "");
    actions.set_margin_top(10);
    actions.set_valign(gtk::Align::Center);

    if let Some(task) = active_task {
        let prog_box = app_common::make_box(true, 4, "");
        prog_box.set_size_request(260, -1);
        let pb = gtk::ProgressBar::new();
        pb.set_fraction(task.fraction.clamp(0.0, 1.0));
        pb.set_show_text(true);
        pb.set_text(Some(&format!(
            "{} ({:.0}%)",
            task.status_text,
            task.fraction * 100.0
        )));
        prog_box.append(&pb);
        actions.append(&prog_box);

        let cancel_btn = gtk::Button::with_label("キャンセル");
        cancel_btn.add_css_class("app-store-get");
        let ctrl_c = Rc::clone(ctrl);
        cancel_btn.connect_clicked(move |_| ctrl_c.cancel_active_task());
        actions.append(&cancel_btn);
    } else if let Some(ref inst) = installed {
        // Primary Open or Update CTA
        if let Some(ref upd) = pending_update {
            let upd_btn = gtk::Button::with_label("アップデート");
            upd_btn.add_css_class("app-store-cta-primary");
            let id = upd.id.clone();
            let name = app.name.clone();
            let scope = upd.scope;
            let ctrl_c = Rc::clone(ctrl);
            upd_btn.connect_clicked(move |_| ctrl_c.start_update(id.clone(), name.clone(), scope));
            actions.append(&upd_btn);

            let open_btn = gtk::Button::with_label("開く");
            open_btn.add_css_class("app-store-get");
            let id = inst.id.clone();
            let scope = inst.scope;
            let ctrl_c = Rc::clone(ctrl);
            open_btn.connect_clicked(move |_| ctrl_c.launch_app(&id, scope));
            actions.append(&open_btn);
        } else {
            let open_btn = gtk::Button::with_label("開く");
            open_btn.add_css_class("app-store-cta-primary");
            let id = inst.id.clone();
            let scope = inst.scope;
            let ctrl_c = Rc::clone(ctrl);
            open_btn.connect_clicked(move |_| ctrl_c.launch_app(&id, scope));
            actions.append(&open_btn);
        }

        if !is_nixos_declared {
            let reg_btn = gtk::Button::with_label("宣言管理へ登録");
            reg_btn.add_css_class("app-store-get");
            reg_btn.set_tooltip_text(Some("/etc/nixos/flatpak-apps.json に登録して永続化します"));
            let id = inst.id.clone();
            let name = app.name.clone();
            let origin = if inst.origin.is_empty() {
                app.remote.clone()
            } else {
                inst.origin.clone()
            };
            let scope = inst.scope;
            let ctrl_c = Rc::clone(ctrl);
            reg_btn.connect_clicked(move |_| {
                ctrl_c.start_install(id.clone(), name.clone(), origin.clone(), scope);
            });
            actions.append(&reg_btn);
        }

        let rm_btn = gtk::Button::with_label("アンインストール");
        rm_btn.add_css_class("app-store-cta-danger");
        let id = inst.id.clone();
        let name = app.name.clone();
        let scope = inst.scope;
        let ctrl_c = Rc::clone(ctrl);
        rm_btn.connect_clicked(move |_| {
            ctrl_c.confirm_and_uninstall(id.clone(), name.clone(), scope);
        });
        actions.append(&rm_btn);
    } else {
        let scope_sel: Rc<Cell<InstallScope>> =
            Rc::new(Cell::new(ctrl.prefs.borrow().default_scope));

        let get_btn = gtk::Button::with_label("入手");
        get_btn.add_css_class("app-store-cta-primary");
        {
            let id = app.id.clone();
            let name = app.name.clone();
            let remote = app.remote.clone();
            let scope_sel = Rc::clone(&scope_sel);
            let ctrl_c = Rc::clone(ctrl);
            get_btn.connect_clicked(move |_| {
                ctrl_c.start_install(id.clone(), name.clone(), remote.clone(), scope_sel.get());
            });
        }
        actions.append(&get_btn);

        let scope_model = gtk::StringList::new(&["ユーザー", "システム"]);
        let scope_dd = gtk::DropDown::new(Some(scope_model), gtk::Expression::NONE);
        scope_dd.set_selected(if scope_sel.get() == InstallScope::User {
            0
        } else {
            1
        });
        scope_dd.set_valign(gtk::Align::Center);
        scope_dd.set_tooltip_text(Some("インストール先スコープ"));
        {
            let scope_sel = Rc::clone(&scope_sel);
            scope_dd.connect_selected_notify(move |dd| {
                scope_sel.set(if dd.selected() == 0 {
                    InstallScope::User
                } else {
                    InstallScope::System
                });
            });
        }
        actions.append(&scope_dd);
    }

    // Overflow / Utility menu button
    let more_menu_btn = gtk::MenuButton::new();
    more_menu_btn.set_icon_name("view-more-symbolic");
    more_menu_btn.add_css_class("app-store-glass-btn");
    more_menu_btn.set_tooltip_text(Some("その他の操作"));

    let pop = gtk::Popover::new();
    let pop_box = app_common::make_box(true, 2, "app-store-popover-menu");

    let add_pop_item = |label: &str, cb: Box<dyn Fn()>| {
        let b = gtk::Button::new();
        b.add_css_class("flat");
        b.set_halign(gtk::Align::Fill);
        let lbl = app_common::make_label(label, "", false, false, true);
        lbl.set_halign(gtk::Align::Fill);
        b.set_child(Some(&lbl));
        let p_c = pop.clone();
        b.connect_clicked(move |_| {
            p_c.popdown();
            cb();
        });
        pop_box.append(&b);
    };

    {
        let id = app.id.clone();
        let ctrl_c = Rc::clone(ctrl);
        add_pop_item(
            "Flatpak ID をコピー",
            Box::new(move || ctrl_c.copy_to_clipboard(&id, "Flatpak ID をコピーしました")),
        );
    }
    {
        let snippet = format!("\"{}\"  # {}", app.id, app.name);
        let ctrl_c = Rc::clone(ctrl);
        add_pop_item(
            "NixOS flatpak.nix 用スニペットをコピー",
            Box::new(move || {
                ctrl_c.copy_to_clipboard(&snippet, "NixOS flatpak.nix 用の宣言行をコピーしました")
            }),
        );
    }
    {
        let url = app.flathub_url();
        add_pop_item(
            "Flathub Web ページを開く",
            Box::new(move || flatpak::open_external_url(&url)),
        );
    }
    pop.set_child(Some(&pop_box));
    more_menu_btn.set_popover(Some(&pop));
    actions.append(&more_menu_btn);

    head_meta.append(&actions);
    header.append(&head_meta);
    root.append(&header);

    // ------------------------------------------------------------ macOS Info Strip
    let strip = build_info_strip(app, installed.as_ref());
    root.append(&strip);

    // ------------------------------------------------------------ Screenshots Carousel
    if !app.screenshots.is_empty() {
        root.append(&build_screenshot_carousel(&app.screenshots, &ctrl.window));
    }

    // ------------------------------------------------------------ Description
    if !app.description.is_empty() {
        root.append(&make_section_header("説明", None, None));
        let desc_panel = app_common::make_box(true, 10, "app-store-panel");
        let full_desc = app.description.clone();
        let is_long = full_desc.chars().count() > 460;
        let short_desc: String = if is_long {
            format!("{}…", full_desc.chars().take(460).collect::<String>())
        } else {
            full_desc.clone()
        };

        let lbl = app_common::make_label(
            &short_desc,
            "app-store-description-text",
            true,
            true,
            false,
        );
        desc_panel.append(&lbl);

        if is_long {
            let expanded = Rc::new(Cell::new(false));
            let toggle = gtk::Button::with_label("続きを読む");
            toggle.add_css_class("app-store-see-all");
            toggle.set_halign(gtk::Align::End);
            let lbl_c = lbl.clone();
            toggle.connect_clicked(move |b| {
                let next = !expanded.get();
                expanded.set(next);
                if next {
                    lbl_c.set_label(&full_desc);
                    b.set_label("折りたたむ");
                } else {
                    lbl_c.set_label(&short_desc);
                    b.set_label("続きを読む");
                }
            });
            desc_panel.append(&toggle);
        }
        root.append(&desc_panel);
    }

    // ------------------------------------------------------------ What's New (Releases)
    if let Some(latest) = app.releases.first() {
        let date_str = format_unix_date(latest.timestamp);
        root.append(&make_section_header(
            "新機能",
            Some(&format!("バージョン {} · {}", latest.version, date_str)),
            None,
        ));
        let rel_panel = app_common::make_box(true, 8, "app-store-panel");
        let body = if latest.description.is_empty() {
            format!("バージョン {} がリリースされました。", latest.version)
        } else {
            latest.description.clone()
        };
        rel_panel.append(&app_common::make_label(
            &body,
            "app-store-description-text",
            true,
            true,
            false,
        ));
        root.append(&rel_panel);
    }

    // ------------------------------------------------------------ Sandbox & Privacy (Installed)
    if let Some(ref inst) = installed {
        let perms = flatpak::inspect_permissions(&inst.id, inst.scope);
        if !perms.is_empty() {
            root.append(&make_section_header(
                "プライバシーとサンドボックス",
                Some("Flatpak サンドボックスの実際の権限"),
                None,
            ));
            let pflow = gtk::FlowBox::new();
            pflow.set_selection_mode(gtk::SelectionMode::None);
            pflow.set_homogeneous(true);
            pflow.set_min_children_per_line(1);
            pflow.set_max_children_per_line(2);
            pflow.set_column_spacing(12);
            pflow.set_row_spacing(12);

            for perm in perms {
                let card = app_common::make_box(false, 12, "app-store-perm-card");
                let icon = gtk::Image::from_icon_name(perm.icon);
                icon.set_pixel_size(22);
                icon.add_css_class(if perm.caution {
                    "app-store-perm-icon-caution"
                } else {
                    "app-store-perm-icon-safe"
                });
                icon.set_valign(gtk::Align::Center);
                card.append(&icon);

                let text = app_common::make_box(true, 2, "");
                text.set_hexpand(true);
                text.append(&app_common::make_label(
                    &perm.title,
                    "app-store-lockup-title",
                    false,
                    false,
                    true,
                ));
                text.append(&app_common::make_label(
                    &perm.detail,
                    "app-store-lockup-sub",
                    true,
                    false,
                    false,
                ));
                card.append(&text);
                pflow.insert(&card, -1);
            }
            root.append(&pflow);
        }
    }

    // ------------------------------------------------------------ Information & Links
    root.append(&make_section_header("情報", None, None));
    let info_group = adw::PreferencesGroup::new();

    let add_kv = |title: &str, value: &str| {
        if value.is_empty() {
            return;
        }
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(value)
            .build();
        info_group.add(&row);
    };

    add_kv("アプリ ID", &app.id);
    add_kv("開発元", &app.developer);
    add_kv(
        "ライセンス",
        if app.license.is_empty() {
            "記載なし"
        } else {
            &app.license
        },
    );
    add_kv("カテゴリー", &app.xdg_categories.join(" / "));
    if !app.runtime.is_empty() {
        add_kv("ランタイム", &app.runtime);
    }
    if let Some(ref inst) = installed {
        add_kv(
            "インストール状態",
            &format!(
                "{} · {} ({})",
                inst.scope.label_ja(),
                inst.installed_size,
                inst.origin
            ),
        );
    }

    let add_link_row = |title: &str, url: Option<&String>| {
        let Some(url) = url else {
            return;
        };
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(url)
            .activatable(true)
            .build();
        let arrow = gtk::Image::from_icon_name("adw-external-link-symbolic");
        row.add_suffix(&arrow);
        let u = url.clone();
        row.connect_activated(move |_| flatpak::open_external_url(&u));
        info_group.add(&row);
    };

    add_link_row("公式サイト", app.urls.homepage.as_ref());
    add_link_row("ソースコード", app.urls.vcs_browser.as_ref());
    add_link_row("ヘルプ・ドキュメント", app.urls.help.as_ref());
    add_link_row("バグ報告", app.urls.bugtracker.as_ref());
    add_link_row("寄付・スポンサー", app.urls.donation.as_ref());
    let fh = app.flathub_url();
    add_link_row("Flathub ページ", Some(&fh));

    root.append(&info_group);

    clamp.set_child(Some(&root));
    scroll.set_child(Some(&clamp));
    scroll.upcast()
}

fn build_info_strip(app: &AppEntry, installed: Option<&crate::model::InstalledApp>) -> gtk::ScrolledWindow {
    let hscroll = gtk::ScrolledWindow::new();
    hscroll.set_vscrollbar_policy(gtk::PolicyType::Never);
    hscroll.set_hscrollbar_policy(gtk::PolicyType::Automatic);

    let strip = app_common::make_box(false, 0, "app-store-info-strip");
    strip.set_homogeneous(true);
    strip.set_hexpand(true);

    let version_val = app
        .latest_version()
        .or_else(|| installed.map(|i| i.version.as_str()).filter(|v| !v.is_empty()))
        .unwrap_or("最新");
    let version_date = format_unix_date(app.latest_timestamp());

    let license_val = if app.is_free_license {
        "オープンソース"
    } else if app.license.is_empty() {
        "一般"
    } else {
        "独自"
    };
    let license_sub = if app.license.is_empty() {
        "Flathub 配布"
    } else {
        app.license.as_str()
    };

    let source_val = if let Some(inst) = installed {
        if !inst.installed_size.is_empty() {
            inst.installed_size.clone()
        } else {
            inst.scope.label_ja().to_string()
        }
    } else {
        "Flatpak".to_string()
    };
    let source_sub = if let Some(inst) = installed {
        format!("{} · {}", inst.origin, inst.scope.label_ja())
    } else {
        app.remote.clone()
    };

    let cells = [
        ("年齢制限", app.age_rating_label(), "OARS レーティング".to_string()),
        ("カテゴリー", app.primary_category().title().to_string(), app.xdg_categories.first().cloned().unwrap_or_default()),
        ("バージョン", version_val.to_string(), version_date),
        ("ライセンス", license_val.to_string(), license_sub.to_string()),
        (
            if installed.is_some() { "サイズ" } else { "配布形式" },
            source_val,
            source_sub,
        ),
    ];

    let total = cells.len();
    for (idx, (heading, val, cap)) in cells.into_iter().enumerate() {
        let cls = if idx + 1 == total {
            "app-store-strip-cell last-cell"
        } else {
            "app-store-strip-cell"
        };
        let cell = app_common::make_box(true, 3, cls);
        cell.set_halign(gtk::Align::Fill);
        cell.set_size_request(116, -1);

        let h = app_common::make_label(heading, "app-store-strip-heading", false, false, true);
        h.set_halign(gtk::Align::Center);
        let v = app_common::make_label(&val, "app-store-strip-value", false, false, true);
        v.set_halign(gtk::Align::Center);
        v.set_max_width_chars(18);
        let c = app_common::make_label(&cap, "app-store-strip-caption", false, false, true);
        c.set_halign(gtk::Align::Center);
        c.set_max_width_chars(18);

        cell.append(&h);
        cell.append(&v);
        cell.append(&c);
        strip.append(&cell);
    }

    hscroll.set_child(Some(&strip));
    hscroll
}

fn build_screenshot_carousel(
    screenshots: &[Screenshot],
    parent_win: &adw::ApplicationWindow,
) -> gtk::Box {
    let wrap = app_common::make_box(true, 10, "");
    let overlay = gtk::Overlay::new();

    let carousel = adw::Carousel::new();
    carousel.set_hexpand(true);
    carousel.set_spacing(16);
    carousel.set_allow_scroll_wheel(false);
    carousel.set_interactive(true);

    for sc in screenshots {
        let slide = app_common::make_box(true, 6, "");
        slide.set_halign(gtk::Align::Fill);
        slide.set_hexpand(true);

        let frame = make_async_picture(
            Some(sc.thumb_url.clone()),
            -1,
            380,
            false,
            "app-store-screenshot-frame",
        );
        frame.set_hexpand(true);
        frame.set_tooltip_text(Some("クリックして拡大表示"));

        let click = gtk::GestureClick::new();
        let full_url = sc.full_url.clone();
        let caption = sc.caption.clone();
        let win_c = parent_win.clone();
        click.connect_released(move |_, _, _, _| {
            open_screenshot_lightbox(&win_c, &full_url, caption.as_deref());
        });
        frame.add_controller(click);
        slide.append(&frame);

        if let Some(ref cap) = sc.caption {
            let clbl = app_common::make_label(cap, "app-store-page-subtitle", true, false, true);
            clbl.set_halign(gtk::Align::Center);
            slide.append(&clbl);
        }

        carousel.append(&slide);
    }

    overlay.set_child(Some(&carousel));

    if screenshots.len() > 1 {
        let prev = gtk::Button::from_icon_name("go-previous-symbolic");
        prev.add_css_class("app-store-carousel-arrow");
        prev.set_halign(gtk::Align::Start);
        prev.set_valign(gtk::Align::Center);
        prev.set_margin_start(12);

        let next = gtk::Button::from_icon_name("go-next-symbolic");
        next.add_css_class("app-store-carousel-arrow");
        next.set_halign(gtk::Align::End);
        next.set_valign(gtk::Align::Center);
        next.set_margin_end(12);

        let c_p = carousel.clone();
        prev.connect_clicked(move |_| {
            let n = c_p.n_pages();
            if n == 0 {
                return;
            }
            let cur = c_p.position().round() as u32;
            c_p.scroll_to(&c_p.nth_page(if cur == 0 { n - 1 } else { cur - 1 }), true);
        });
        let c_n = carousel.clone();
        next.connect_clicked(move |_| {
            let n = c_n.n_pages();
            if n == 0 {
                return;
            }
            let cur = c_n.position().round() as u32;
            c_n.scroll_to(&c_n.nth_page((cur + 1) % n), true);
        });

        overlay.add_overlay(&prev);
        overlay.add_overlay(&next);
    }

    wrap.append(&overlay);

    if screenshots.len() > 1 {
        let dots = adw::CarouselIndicatorDots::new();
        dots.set_carousel(Some(&carousel));
        dots.set_halign(gtk::Align::Center);
        wrap.append(&dots);
    }

    wrap
}

fn format_unix_date(ts: i64) -> String {
    if ts <= 0 {
        return "最新リリース".to_string();
    }
    DateTime::<Utc>::from_timestamp(ts, 0)
        .map(|dt| dt.format("%Y/%m/%d").to_string())
        .unwrap_or_else(|| "最新リリース".to_string())
}
