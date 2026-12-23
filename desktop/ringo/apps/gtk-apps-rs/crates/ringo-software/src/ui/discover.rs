//! macOS App Store-inspired "Discover" (見つける) editorial page.

use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;

use crate::model::{AppEntry, CatalogSnapshot, StoreCategory};
use crate::ui::widgets::{
    make_action_button, make_app_icon, make_app_lockup, make_section_header,
    make_visual_preview_card, spawn_image_fetch,
};
use crate::ui::{NavRoute, StoreController};

pub fn build_discover_page(ctrl: &Rc<StoreController>) -> gtk::Widget {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);
    scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(1160);
    clamp.set_tightening_threshold(800);

    let root = app_common::make_box(true, 10, "");
    root.set_margin_start(28);
    root.set_margin_end(28);
    root.set_margin_top(10);
    root.set_margin_bottom(36);

    // Large macOS App Store title
    let header_box = app_common::make_box(true, 2, "");
    header_box.set_margin_bottom(10);
    header_box.append(&app_common::make_label(
        "見つける",
        "app-store-large-title",
        false,
        false,
        false,
    ));

    let snap = ctrl.catalog.borrow();
    let total_apps = snap.apps.len();
    let installed_count = snap.installed.len();
    header_box.append(&app_common::make_label(
        &format!("Ringo App Store · {total_apps} 件のアプリ · インストール済み {installed_count} 件"),
        "app-store-page-subtitle",
        false,
        false,
        true,
    ));
    root.append(&header_box);

    if snap.apps.is_empty() {
        let empty = build_empty_catalog_state(ctrl);
        root.append(&empty);
        clamp.set_child(Some(&root));
        scroll.set_child(Some(&clamp));
        return scroll.upcast();
    }

    // 1. Editorial Hero Carousel
    let hero_apps = pick_hero_apps(&snap);
    if !hero_apps.is_empty() {
        root.append(&build_hero_carousel(&hero_apps, ctrl));
    }

    // 2. Popular Apps — 3-column macOS App Store Lockup Grid
    let popular = pick_collection(&snap, &snap.collections.popular, 9, &HashSet::new());
    if !popular.is_empty() {
        let ctrl_c = Rc::clone(ctrl);
        root.append(&make_section_header(
            "人気のアプリ",
            Some("Flathub で多くのユーザーに選ばれている定番ソフトウェア"),
            Some(Box::new(move || {
                ctrl_c.navigate(NavRoute::Category(StoreCategory::Create));
            })),
        ));
        root.append(&build_lockup_grid(&popular, ctrl));
    }

    // 3. Visual Screenshot Showcase Shelf (Recently Updated / Visual Picks)
    let mut used_ids: HashSet<String> = popular.iter().take(4).map(|a| a.id.clone()).collect();
    let visual_picks = pick_visual_showcase(&snap, &used_ids, 8);
    if !visual_picks.is_empty() {
        for a in &visual_picks {
            used_ids.insert(a.id.clone());
        }
        root.append(&make_section_header(
            "注目のアップデート & ビジュアルピックアップ",
            Some("スクリーンショット付きでチェックする話題のアプリ"),
            None,
        ));
        root.append(&build_visual_shelf(&visual_picks, ctrl));
    }

    // 4. Trending & New — 3-column Lockup Grid
    let trending = pick_collection(&snap, &snap.collections.trending, 9, &used_ids);
    if !trending.is_empty() {
        let ctrl_c = Rc::clone(ctrl);
        root.append(&make_section_header(
            "トレンド & 新着",
            Some("いま注目を集めているオープンソース & デスクトップアプリ"),
            Some(Box::new(move || {
                ctrl_c.navigate(NavRoute::Category(StoreCategory::Develop));
            })),
        ));
        root.append(&build_lockup_grid(&trending, ctrl));
    }

    // 5. Vibrant Categories Grid
    root.append(&make_section_header(
        "カテゴリーから探す",
        Some("用途に合わせたコレクション"),
        None,
    ));
    root.append(&build_category_grid(&snap, ctrl));

    drop(snap);

    clamp.set_child(Some(&root));
    scroll.set_child(Some(&clamp));
    scroll.upcast()
}

fn build_empty_catalog_state(ctrl: &Rc<StoreController>) -> gtk::Box {
    let card = app_common::make_box(true, 12, "app-store-status-card");
    card.set_halign(gtk::Align::Fill);
    card.set_margin_top(20);

    let icon = gtk::Image::from_icon_name("system-software-install-symbolic");
    icon.set_pixel_size(56);
    card.append(&icon);

    let t = app_common::make_label("カタログデータを取得してください", "app-store-section-title", true, false, false);
    t.set_halign(gtk::Align::Center);
    card.append(&t);

    let d = app_common::make_label(
        "Flatpak の AppStream カタログがまだローカルにキャッシュされていません。下のボタンで最新カタログを取得できます。",
        "app-store-page-subtitle",
        true,
        false,
        false,
    );
    d.set_halign(gtk::Align::Center);
    card.append(&d);

    let btn = gtk::Button::with_label("カタログを取得");
    btn.add_css_class("app-store-cta-primary");
    btn.set_halign(gtk::Align::Center);
    let ctrl_c = Rc::clone(ctrl);
    btn.connect_clicked(move |_| ctrl_c.refresh_catalog_from_network());
    card.append(&btn);

    card
}

fn pick_hero_apps(snap: &CatalogSnapshot) -> Vec<AppEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut try_add = |id: &str| {
        if out.len() >= 6 || !seen.insert(id.to_string()) {
            return;
        }
        if let Some(app) = snap.get(id) {
            if !app.screenshots.is_empty() {
                out.push(app.clone());
            }
        }
    };

    if let Some(ref aotd) = snap.collections.app_of_the_day {
        try_add(aotd);
    }
    for id in &snap.collections.trending {
        try_add(id);
    }
    for id in &snap.collections.popular {
        try_add(id);
    }
    for app in &snap.apps {
        if app.verified && app.has_visual_richness() && app.brand_dark.is_some() {
            try_add(&app.id);
        }
    }
    out
}

fn pick_collection(
    snap: &CatalogSnapshot,
    ids: &[String],
    limit: usize,
    exclude: &HashSet<String>,
) -> Vec<AppEntry> {
    let mut out = Vec::new();
    let mut seen = exclude.clone();
    for id in ids {
        if out.len() >= limit {
            break;
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(app) = snap.get(id) {
            out.push(app.clone());
        }
    }
    // Fill with verified rich apps if needed
    if out.len() < limit {
        for app in &snap.apps {
            if out.len() >= limit {
                break;
            }
            if app.verified && app.has_visual_richness() && seen.insert(app.id.clone()) {
                out.push(app.clone());
            }
        }
    }
    out
}

fn pick_visual_showcase(
    snap: &CatalogSnapshot,
    exclude: &HashSet<String>,
    limit: usize,
) -> Vec<AppEntry> {
    let mut out = Vec::new();
    let mut seen = exclude.clone();

    for id in snap
        .collections
        .recently_updated
        .iter()
        .chain(snap.collections.recently_added.iter())
        .chain(snap.collections.popular.iter())
    {
        if out.len() >= limit {
            break;
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(app) = snap.get(id) {
            if app.has_visual_richness() {
                out.push(app.clone());
            }
        }
    }
    if out.len() < limit {
        let mut by_recent: Vec<&AppEntry> = snap
            .apps
            .iter()
            .filter(|a| a.has_visual_richness() && !seen.contains(&a.id))
            .collect();
        by_recent.sort_by(|a, b| b.latest_timestamp().cmp(&a.latest_timestamp()));
        for app in by_recent.into_iter().take(limit - out.len()) {
            out.push(app.clone());
        }
    }
    out
}

fn build_hero_carousel(apps: &[AppEntry], ctrl: &Rc<StoreController>) -> gtk::Box {
    let wrapper = app_common::make_box(true, 10, "");
    let overlay = gtk::Overlay::new();

    let carousel = adw::Carousel::new();
    carousel.set_hexpand(true);
    carousel.set_spacing(16);
    carousel.set_allow_scroll_wheel(false);
    carousel.set_interactive(true);

    let kickers = [
        "今日のアプリ",
        "エディターのおすすめ",
        "注目のアプリ",
        "クリエイター必携",
        "人気の特集",
        "おすすめピックアップ",
    ];

    for (idx, app) in apps.iter().enumerate() {
        let kicker = kickers[idx % kickers.len()];
        let card = build_hero_banner_card(app, kicker, idx, ctrl);
        carousel.append(&card);
    }

    overlay.set_child(Some(&carousel));

    if apps.len() > 1 {
        let prev = gtk::Button::from_icon_name("go-previous-symbolic");
        prev.add_css_class("app-store-carousel-arrow");
        prev.set_halign(gtk::Align::Start);
        prev.set_valign(gtk::Align::Center);
        prev.set_margin_start(14);

        let next = gtk::Button::from_icon_name("go-next-symbolic");
        next.add_css_class("app-store-carousel-arrow");
        next.set_halign(gtk::Align::End);
        next.set_valign(gtk::Align::Center);
        next.set_margin_end(14);

        let c_prev = carousel.clone();
        prev.connect_clicked(move |_| {
            let n = c_prev.n_pages();
            if n == 0 {
                return;
            }
            let cur = c_prev.position().round() as u32;
            let target = if cur == 0 { n - 1 } else { cur - 1 };
            c_prev.scroll_to(&c_prev.nth_page(target), true);
        });

        let c_next = carousel.clone();
        next.connect_clicked(move |_| {
            let n = c_next.n_pages();
            if n == 0 {
                return;
            }
            let cur = c_next.position().round() as u32;
            let target = (cur + 1) % n;
            c_next.scroll_to(&c_next.nth_page(target), true);
        });

        overlay.add_overlay(&prev);
        overlay.add_overlay(&next);
    }

    wrapper.append(&overlay);

    if apps.len() > 1 {
        let dots = adw::CarouselIndicatorDots::new();
        dots.set_carousel(Some(&carousel));
        dots.set_halign(gtk::Align::Center);
        wrapper.append(&dots);
    }

    wrapper
}

pub fn build_hero_banner_card(
    app: &AppEntry,
    kicker: &str,
    palette_idx: usize,
    ctrl: &Rc<StoreController>,
) -> gtk::Overlay {
    let card = gtk::Overlay::new();
    card.set_size_request(-1, 312);
    card.set_hexpand(true);
    card.set_overflow(gtk::Overflow::Hidden);
    card.add_css_class("app-store-hero-card");
    card.add_css_class(&format!("hero-palette-{}", palette_idx % 6));

    // Dynamic custom branding gradient if AppStream provides primary colors
    if let Some(ref dark_hex) = app.brand_dark {
        let light_hex = app.brand_light.as_deref().unwrap_or(dark_hex);
        let provider = gtk::CssProvider::new();
        let css = format!(
            ".app-store-hero-card {{ background-image: linear-gradient(135deg, {dark_hex} 0%, color-mix(in srgb, {light_hex} 40%, {dark_hex}) 55%, #12141d 100%); }}"
        );
        provider.load_from_string(&css);
        #[allow(deprecated)]
        card.style_context()
            .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 10);
    }

    // Background screenshot artwork layer (loaded asynchronously)
    let bg_pic = gtk::Picture::new();
    bg_pic.set_hexpand(true);
    bg_pic.set_vexpand(true);
    bg_pic.set_can_shrink(true);
    bg_pic.set_content_fit(gtk::ContentFit::Cover);
    card.set_child(Some(&bg_pic));

    if let Some(url) = app.primary_screenshot_thumb() {
        let weak = bg_pic.downgrade();
        spawn_image_fetch(url.to_string(), move |path| {
            let Some(pic) = weak.upgrade() else {
                return;
            };
            if let Ok(tex) = gtk::gdk::Texture::from_filename(&path) {
                pic.set_paintable(Some(&tex));
            }
        });
    }

    // Scrim + editorial foreground overlay
    let fg = app_common::make_box(true, 0, "app-store-hero-scrim");
    fg.set_hexpand(true);
    fg.set_vexpand(true);

    let top_content = app_common::make_box(true, 6, "");
    top_content.set_margin_start(28);
    top_content.set_margin_end(28);
    top_content.set_margin_top(24);
    top_content.set_margin_bottom(16);
    top_content.set_vexpand(true);
    top_content.set_valign(gtk::Align::End);

    let kicker_lbl = app_common::make_label(kicker, "app-store-hero-kicker", false, false, false);
    kicker_lbl.set_halign(gtk::Align::Start);
    top_content.append(&kicker_lbl);

    let title_lbl = app_common::make_label(&app.name, "app-store-hero-title", true, false, true);
    title_lbl.set_lines(1);
    top_content.append(&title_lbl);

    if !app.summary.is_empty() {
        let sum_lbl =
            app_common::make_label(&app.summary, "app-store-hero-summary", true, false, true);
        sum_lbl.set_lines(2);
        top_content.append(&sum_lbl);
    }

    // Clicking the hero body opens product detail page
    let click = gtk::GestureClick::new();
    let app_id = app.id.clone();
    let ctrl_c = Rc::clone(ctrl);
    click.connect_released(move |_, _, _, _| {
        ctrl_c.open_app_detail(&app_id);
    });
    top_content.add_controller(click);
    fg.append(&top_content);

    // Frosted bottom lockup bar
    let footer = app_common::make_box(false, 12, "app-store-hero-footer");
    footer.set_valign(gtk::Align::Center);

    let icon = make_app_icon(app, 46);
    footer.append(&icon);

    let meta = app_common::make_box(true, 2, "");
    meta.set_hexpand(true);
    meta.set_valign(gtk::Align::Center);

    let fn_row = app_common::make_box(false, 5, "");
    fn_row.append(&app_common::make_label(
        &app.name,
        "app-store-hero-footer-name",
        false,
        false,
        true,
    ));
    if app.verified {
        let v = gtk::Image::from_icon_name("emblem-ok-symbolic");
        v.add_css_class("app-store-verified-icon");
        fn_row.append(&v);
    }
    meta.append(&fn_row);

    let dev = if !app.developer.is_empty() {
        format!("{} · {}", app.developer, app.primary_category().title())
    } else {
        app.primary_category().title().to_string()
    };
    meta.append(&app_common::make_label(
        &dev,
        "app-store-hero-footer-dev",
        false,
        false,
        true,
    ));

    let fclick = gtk::GestureClick::new();
    let app_id2 = app.id.clone();
    let ctrl_c2 = Rc::clone(ctrl);
    fclick.connect_released(move |_, _, _, _| {
        ctrl_c2.open_app_detail(&app_id2);
    });
    meta.add_controller(fclick);
    footer.append(&meta);

    let cta = make_action_button(app, ctrl, "app-store-hero-cta");
    footer.append(&cta);

    fg.append(&footer);
    card.add_overlay(&fg);
    card
}

pub fn build_lockup_grid(apps: &[AppEntry], ctrl: &Rc<StoreController>) -> gtk::FlowBox {
    let flow = gtk::FlowBox::new();
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_min_children_per_line(1);
    flow.set_max_children_per_line(3);
    flow.set_column_spacing(18);
    flow.set_row_spacing(4);

    for app in apps {
        flow.insert(&make_app_lockup(app, ctrl), -1);
    }
    flow
}

fn build_visual_shelf(apps: &[AppEntry], ctrl: &Rc<StoreController>) -> gtk::ScrolledWindow {
    let hscroll = gtk::ScrolledWindow::new();
    hscroll.set_vscrollbar_policy(gtk::PolicyType::Never);
    hscroll.set_hscrollbar_policy(gtk::PolicyType::Automatic);
    hscroll.set_min_content_height(262);

    let row = app_common::make_box(false, 16, "");
    row.set_margin_top(4);
    row.set_margin_bottom(10);
    row.set_margin_start(2);
    row.set_margin_end(2);

    for app in apps {
        row.append(&make_visual_preview_card(app, ctrl));
    }

    hscroll.set_child(Some(&row));
    hscroll
}

fn build_category_grid(snap: &CatalogSnapshot, ctrl: &Rc<StoreController>) -> gtk::FlowBox {
    let flow = gtk::FlowBox::new();
    flow.set_selection_mode(gtk::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_min_children_per_line(2);
    flow.set_max_children_per_line(3);
    flow.set_column_spacing(14);
    flow.set_row_spacing(14);

    for cat in StoreCategory::ALL {
        let count = snap
            .apps
            .iter()
            .filter(|a| a.store_categories.contains(&cat))
            .count();

        let card = app_common::make_box(false, 12, "app-store-cat-card");
        card.set_valign(gtk::Align::Center);

        let badge = app_common::make_box(true, 0, &format!("app-store-cat-badge {}", cat.css_class()));
        badge.set_halign(gtk::Align::Center);
        badge.set_valign(gtk::Align::Center);
        let icon = gtk::Image::from_icon_name(cat.icon_name());
        icon.set_pixel_size(22);
        icon.set_halign(gtk::Align::Center);
        icon.set_valign(gtk::Align::Center);
        icon.set_vexpand(true);
        badge.append(&icon);
        card.append(&badge);

        let text = app_common::make_box(true, 2, "");
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        text.append(&app_common::make_label(
            cat.title(),
            "app-store-lockup-title",
            false,
            false,
            true,
        ));
        text.append(&app_common::make_label(
            &format!("{count} 件のアプリ"),
            "app-store-lockup-sub",
            false,
            false,
            true,
        ));
        card.append(&text);

        let click = gtk::GestureClick::new();
        let ctrl_c = Rc::clone(ctrl);
        click.connect_released(move |_, _, _, _| {
            ctrl_c.navigate(NavRoute::Category(cat));
        });
        card.add_controller(click);

        flow.insert(&card, -1);
    }

    flow
}
