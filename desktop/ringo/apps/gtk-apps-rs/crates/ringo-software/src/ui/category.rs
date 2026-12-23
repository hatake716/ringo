//! Category browse page with hero spotlight, subcategory filter pills, sorting, and lazy pagination.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;

use crate::model::{AppEntry, StoreCategory};
use crate::ui::discover::{build_hero_banner_card, build_lockup_grid};
use crate::ui::widgets::{make_app_lockup, make_section_header};
use crate::ui::StoreController;

const PAGE_SIZE: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Featured,
    Recent,
    Name,
}

pub fn build_category_page(cat: StoreCategory, ctrl: &Rc<StoreController>) -> gtk::Widget {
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

    // Collect apps belonging to this category and rank popular/trending first.
    let snap = ctrl.catalog.borrow();
    let mut pop_rank: HashMap<&str, usize> = HashMap::new();
    for (i, id) in snap
        .collections
        .popular
        .iter()
        .chain(snap.collections.trending.iter())
        .enumerate()
    {
        pop_rank.entry(id.as_str()).or_insert(i);
    }

    let mut all_in_cat: Vec<AppEntry> = snap
        .apps
        .iter()
        .filter(|a| a.store_categories.contains(&cat))
        .cloned()
        .collect();
    all_in_cat.sort_by(|a, b| {
        let ra = pop_rank.get(a.id.as_str()).copied().unwrap_or(usize::MAX);
        let rb = pop_rank.get(b.id.as_str()).copied().unwrap_or(usize::MAX);
        ra.cmp(&rb)
            .then_with(|| b.verified.cmp(&a.verified))
            .then_with(|| b.has_visual_richness().cmp(&a.has_visual_richness()))
            .then_with(|| b.latest_timestamp().cmp(&a.latest_timestamp()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    drop(snap);

    // Header
    let header = app_common::make_box(false, 12, "");
    header.set_margin_bottom(8);
    let title_col = app_common::make_box(true, 2, "");
    title_col.set_hexpand(true);
    title_col.append(&app_common::make_label(
        cat.title(),
        "app-store-large-title",
        false,
        false,
        false,
    ));
    title_col.append(&app_common::make_label(
        &format!("{} · {} 件のアプリ", cat.subtitle(), all_in_cat.len()),
        "app-store-page-subtitle",
        false,
        false,
        true,
    ));
    header.append(&title_col);

    // Sort dropdown
    let sort_list = gtk::StringList::new(&["おすすめ順", "最近の更新順", "名前順"]);
    let sort_dd = gtk::DropDown::new(Some(sort_list), gtk::Expression::NONE);
    sort_dd.set_valign(gtk::Align::Center);
    header.append(&sort_dd);
    root.append(&header);

    // Category Hero Spotlight (best visually rich app in category)
    if let Some(hero) = all_in_cat.iter().find(|a| a.has_visual_richness()) {
        let palette_idx = StoreCategory::ALL
            .iter()
            .position(|c| *c == cat)
            .unwrap_or(0);
        let banner = build_hero_banner_card(
            hero,
            &format!("{}の注目アプリ", cat.title()),
            palette_idx,
            ctrl,
        );
        root.append(&banner);
    }

    // Subcategory filter pills
    let sub_scroll = gtk::ScrolledWindow::new();
    sub_scroll.set_vscrollbar_policy(gtk::PolicyType::Never);
    sub_scroll.set_hscrollbar_policy(gtk::PolicyType::Automatic);
    sub_scroll.set_margin_top(6);
    sub_scroll.set_margin_bottom(4);

    let pill_box = app_common::make_box(false, 8, "");
    let subcats = cat.subcategories();
    let active_sub: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let sort_mode: Rc<Cell<SortMode>> = Rc::new(Cell::new(SortMode::Featured));
    let shown_count: Rc<Cell<usize>> = Rc::new(Cell::new(PAGE_SIZE));
    let all_apps_rc = Rc::new(all_in_cat);

    let count_lbl = app_common::make_label("", "app-store-section-sub", false, false, true);
    let section_hdr = make_section_header("すべてのアプリ", None, None);
    section_hdr.append(&count_lbl);
    root.append(&section_hdr);

    let grid_holder = app_common::make_box(true, 10, "");
    root.append(&grid_holder);

    let more_btn = gtk::Button::with_label("さらに表示");
    more_btn.add_css_class("app-store-get");
    more_btn.set_halign(gtk::Align::Center);
    more_btn.set_margin_top(8);
    root.append(&more_btn);

    let pill_buttons: Rc<RefCell<Vec<gtk::Button>>> = Rc::new(RefCell::new(Vec::new()));

    let render_grid: Rc<dyn Fn()> = {
        let all_apps = Rc::clone(&all_apps_rc);
        let active_sub = Rc::clone(&active_sub);
        let sort_mode = Rc::clone(&sort_mode);
        let shown_count = Rc::clone(&shown_count);
        let grid_holder = grid_holder.clone();
        let more_btn = more_btn.clone();
        let count_lbl = count_lbl.clone();
        let ctrl_c = Rc::clone(ctrl);
        Rc::new(move || {
            app_common::clear_box(&grid_holder);
            let mut filtered: Vec<AppEntry> = match active_sub.get() {
                None => (*all_apps).clone(),
                Some(idx) => {
                    let (_, tags) = subcats[idx];
                    all_apps
                        .iter()
                        .filter(|a| {
                            a.xdg_categories
                                .iter()
                                .any(|c| tags.iter().any(|t| t.eq_ignore_ascii_case(c)))
                        })
                        .cloned()
                        .collect()
                }
            };

            match sort_mode.get() {
                SortMode::Featured => {}
                SortMode::Recent => {
                    filtered.sort_by(|a, b| b.latest_timestamp().cmp(&a.latest_timestamp()));
                }
                SortMode::Name => {
                    filtered.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                }
            }

            let total = filtered.len();
            let limit = shown_count.get().min(total);
            count_lbl.set_label(&format!("{limit} / {total} 件表示"));

            if filtered.is_empty() {
                let empty = app_common::make_label(
                    "この絞り込み条件に一致するアプリはありません。",
                    "app-store-page-subtitle",
                    false,
                    false,
                    false,
                );
                empty.set_margin_top(16);
                grid_holder.append(&empty);
                more_btn.set_visible(false);
                return;
            }

            let flow = build_lockup_grid(&filtered[..limit], &ctrl_c);
            grid_holder.append(&flow);

            if limit < total {
                more_btn.set_visible(true);
                more_btn.set_label(&format!("さらに表示（残り {} 件）", total - limit));
            } else {
                more_btn.set_visible(false);
            }
        })
    };

    // Build "すべて" + subcategory pill buttons
    let all_pill = gtk::Button::with_label("すべて");
    all_pill.add_css_class("app-store-filter-pill");
    all_pill.add_css_class("active-pill");
    pill_box.append(&all_pill);
    pill_buttons.borrow_mut().push(all_pill.clone());

    {
        let active_sub = Rc::clone(&active_sub);
        let shown_count = Rc::clone(&shown_count);
        let pill_buttons = Rc::clone(&pill_buttons);
        let render = Rc::clone(&render_grid);
        all_pill.connect_clicked(move |_| {
            active_sub.set(None);
            shown_count.set(PAGE_SIZE);
            for (i, b) in pill_buttons.borrow().iter().enumerate() {
                if i == 0 {
                    b.add_css_class("active-pill");
                } else {
                    b.remove_css_class("active-pill");
                }
            }
            render();
        });
    }

    for (idx, (label, _)) in subcats.iter().enumerate() {
        let btn = gtk::Button::with_label(label);
        btn.add_css_class("app-store-filter-pill");
        pill_box.append(&btn);
        pill_buttons.borrow_mut().push(btn.clone());

        let active_sub = Rc::clone(&active_sub);
        let shown_count = Rc::clone(&shown_count);
        let pill_buttons = Rc::clone(&pill_buttons);
        let render = Rc::clone(&render_grid);
        btn.connect_clicked(move |_| {
            active_sub.set(Some(idx));
            shown_count.set(PAGE_SIZE);
            for (i, b) in pill_buttons.borrow().iter().enumerate() {
                if i == idx + 1 {
                    b.add_css_class("active-pill");
                } else {
                    b.remove_css_class("active-pill");
                }
            }
            render();
        });
    }

    sub_scroll.set_child(Some(&pill_box));
    // Insert subcategory pills right above section header
    root.insert_child_after(&sub_scroll, root.first_child().and_then(|w| w.next_sibling()).as_ref());

    {
        let sort_mode = Rc::clone(&sort_mode);
        let shown_count = Rc::clone(&shown_count);
        let render = Rc::clone(&render_grid);
        sort_dd.connect_selected_notify(move |dd| {
            sort_mode.set(match dd.selected() {
                1 => SortMode::Recent,
                2 => SortMode::Name,
                _ => SortMode::Featured,
            });
            shown_count.set(PAGE_SIZE);
            render();
        });
    }

    {
        let shown_count = Rc::clone(&shown_count);
        let all_apps = Rc::clone(&all_apps_rc);
        let active_sub = Rc::clone(&active_sub);
        let sort_mode = Rc::clone(&sort_mode);
        let grid_holder = grid_holder.clone();
        let more_btn_c = more_btn.clone();
        let count_lbl = count_lbl.clone();
        let ctrl_c = Rc::clone(ctrl);
        more_btn.connect_clicked(move |_| {
            let prev = shown_count.get();
            let next = prev + PAGE_SIZE;
            shown_count.set(next);

            let mut filtered: Vec<AppEntry> = match active_sub.get() {
                None => (*all_apps).clone(),
                Some(idx) => {
                    let (_, tags) = subcats[idx];
                    all_apps
                        .iter()
                        .filter(|a| {
                            a.xdg_categories
                                .iter()
                                .any(|c| tags.iter().any(|t| t.eq_ignore_ascii_case(c)))
                        })
                        .cloned()
                        .collect()
                }
            };
            match sort_mode.get() {
                SortMode::Featured => {}
                SortMode::Recent => {
                    filtered.sort_by(|a, b| b.latest_timestamp().cmp(&a.latest_timestamp()));
                }
                SortMode::Name => {
                    filtered.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                }
            }

            let total = filtered.len();
            let limit = next.min(total);
            if let Some(flow) = grid_holder
                .first_child()
                .and_then(|w| w.downcast::<gtk::FlowBox>().ok())
            {
                for app in &filtered[prev.min(total)..limit] {
                    flow.insert(&make_app_lockup(app, &ctrl_c), -1);
                }
            }
            count_lbl.set_label(&format!("{limit} / {total} 件表示"));
            if limit < total {
                more_btn_c.set_label(&format!("さらに表示（残り {} 件）", total - limit));
            } else {
                more_btn_c.set_visible(false);
            }
        });
    }

    render_grid();

    clamp.set_child(Some(&root));
    scroll.set_child(Some(&clamp));
    scroll.upcast()
}
