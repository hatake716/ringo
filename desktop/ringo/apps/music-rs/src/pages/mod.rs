//! 各ページの入口と共通の枠組み。

pub mod home;
pub mod nowplaying;
pub mod playlists;
pub mod radio;
pub mod recent;
pub mod search;
pub mod settings;

use adw::prelude::*;

use crate::context::{AppContext, NavParams};

pub const SIDEBAR_PAGES: &[&str] = &[
    "home",
    "search",
    "radio",
    "recent",
    "nowplaying",
    "playlists",
    "settings",
];

pub fn is_sidebar_page(page_id: &str) -> bool {
    SIDEBAR_PAGES.contains(&page_id)
}

/// 共通のページ骨格 (Adw.NavigationPage + ToolbarView + HeaderBar + ScrolledWindow)。
pub struct PageScaffold {
    pub page: adw::NavigationPage,
    pub header: adw::HeaderBar,
    pub scroller: gtk::ScrolledWindow,
    pub content: gtk::Box,
}

impl PageScaffold {
    pub fn new(title: &str, tag: &str) -> Self {
        let view = adw::ToolbarView::new();
        view.add_css_class("music-page-view");

        let header = adw::HeaderBar::new();
        header.add_css_class("music-page-header");
        header.set_show_title(false);
        view.add_top_bar(&header);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.add_css_class("music-page-scroller");

        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.add_css_class("music-page-body");
        content.set_margin_start(28);
        content.set_margin_end(28);
        content.set_margin_top(8);
        content.set_margin_bottom(100);
        scroller.set_child(Some(&content));
        view.set_content(Some(&scroller));

        let page = adw::NavigationPage::builder()
            .title(title)
            .tag(tag)
            .child(&view)
            .build();
        page.add_css_class("music-page");

        Self {
            page,
            header,
            scroller,
            content,
        }
    }
}

pub fn create_page(ctx: &AppContext, page_id: &str, params: &NavParams) -> adw::NavigationPage {
    match page_id {
        "home" => home::build(ctx),
        "search" => search::build(ctx, &params.query),
        "radio" => radio::build(ctx),
        "recent" => recent::build(ctx),
        "nowplaying" => nowplaying::build(ctx),
        "playlists" => playlists::build_all(ctx),
        "playlist" => playlists::build_detail(ctx, params),
        "settings" => settings::build(ctx, &params.provider),
        _ => home::build(ctx),
    }
}
