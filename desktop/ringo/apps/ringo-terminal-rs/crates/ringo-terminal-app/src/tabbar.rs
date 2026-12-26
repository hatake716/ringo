//! Custom Liquid Glass tab bar for `adw::TabView` with always-visible close buttons.
//!
//! Libadwaita's built-in `AdwTab` hides and disables pointer targeting on the
//! close button (`opacity = 0`, `can-target = false`) for non-selected tabs via
//! internal animations. This widget preserves `adw::TabView` and `adw::TabOverview`
//! while rendering uniform tabs where every tab's close button stays visible and
//! clickable regardless of selection or hover state.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;

pub struct TabBarCallbacks {
    pub on_select_page: Rc<dyn Fn(adw::TabPage)>,
    pub on_close_page: Rc<dyn Fn(adw::TabPage)>,
    pub on_close_other_pages: Rc<dyn Fn(adw::TabPage)>,
    pub on_new_tab: Rc<dyn Fn()>,
}

struct TabItem {
    page: adw::TabPage,
    pill: gtk::Box,
    title_btn: gtk::Button,
    title_label: gtk::Label,
    close_btn: gtk::Button,
}

pub struct TerminalTabBar {
    root: gtk::Box,
    tabs_box: gtk::Box,
    tab_view: adw::TabView,
    autohide: Cell<bool>,
    items: RefCell<Vec<TabItem>>,
    callbacks: TabBarCallbacks,
}

impl TerminalTabBar {
    pub fn new(
        tab_view: &adw::TabView,
        autohide: bool,
        callbacks: TabBarCallbacks,
    ) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.add_css_class("ringo-term-tabbar");
        root.set_hexpand(true);

        let tabs_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tabs_box.add_css_class("ringo-term-tabstrip");
        tabs_box.set_homogeneous(true);
        tabs_box.set_hexpand(true);

        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Automatic);
        scrolled.set_vscrollbar_policy(gtk::PolicyType::Never);
        scrolled.set_propagate_natural_height(true);
        scrolled.set_propagate_natural_width(false);
        scrolled.set_hexpand(true);
        scrolled.set_child(Some(&tabs_box));

        root.append(&scrolled);

        let tb = Rc::new(Self {
            root,
            tabs_box,
            tab_view: tab_view.clone(),
            autohide: Cell::new(autohide),
            items: RefCell::new(Vec::new()),
            callbacks,
        });

        {
            let weak = Rc::downgrade(&tb);
            tab_view.connect_page_attached(move |_, _, _| {
                if let Some(t) = weak.upgrade() {
                    t.rebuild();
                }
            });
        }
        {
            let weak = Rc::downgrade(&tb);
            tab_view.connect_page_detached(move |_, _, _| {
                if let Some(t) = weak.upgrade() {
                    t.rebuild();
                }
            });
        }
        {
            let weak = Rc::downgrade(&tb);
            tab_view.connect_page_reordered(move |_, _, _| {
                if let Some(t) = weak.upgrade() {
                    t.rebuild();
                }
            });
        }
        {
            let weak = Rc::downgrade(&tb);
            tab_view.connect_selected_page_notify(move |_| {
                if let Some(t) = weak.upgrade() {
                    t.sync_state();
                }
            });
        }

        tb.rebuild();
        tb
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.root.upcast_ref()
    }

    pub fn set_autohide(&self, autohide: bool) {
        if self.autohide.get() != autohide {
            self.autohide.set(autohide);
            self.update_visibility(self.tab_view.n_pages());
        }
    }

    fn update_visibility(&self, n_pages: i32) {
        let visible = if self.autohide.get() {
            n_pages > 1
        } else {
            n_pages >= 1
        };
        self.root.set_visible(visible);
    }

    pub fn rebuild(self: &Rc<Self>) {
        while let Some(child) = self.tabs_box.first_child() {
            self.tabs_box.remove(&child);
        }
        let mut items = self.items.borrow_mut();
        items.clear();

        let n = self.tab_view.n_pages();
        self.update_visibility(n);
        let selected = self.tab_view.selected_page();

        for i in 0..n {
            let page = self.tab_view.nth_page(i);
            let is_active = selected.as_ref() == Some(&page) || page.is_selected();

            let pill = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            pill.add_css_class("ringo-term-tab");
            if is_active {
                pill.add_css_class("is-active");
            }
            pill.set_hexpand(true);

            let title_text = page.title();
            let title_label = gtk::Label::new(Some(&title_text));
            title_label.set_ellipsize(pango::EllipsizeMode::End);
            title_label.set_single_line_mode(true);
            title_label.set_hexpand(true);
            title_label.set_xalign(0.5);

            let title_btn = gtk::Button::new();
            title_btn.set_child(Some(&title_label));
            title_btn.add_css_class("flat");
            title_btn.add_css_class("ringo-term-tab-btn");
            title_btn.set_can_focus(false);
            title_btn.set_hexpand(true);
            let tip = page
                .tooltip()
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| title_text.clone());
            title_btn.set_tooltip_text(Some(&tip));
            {
                let cb = Rc::clone(&self.callbacks.on_select_page);
                let p = page.clone();
                title_btn.connect_clicked(move |_| cb(p.clone()));
            }

            let close_btn = gtk::Button::from_icon_name("window-close-symbolic");
            close_btn.add_css_class("flat");
            close_btn.add_css_class("circular");
            close_btn.add_css_class("ringo-term-tab-close");
            close_btn.set_can_focus(false);
            close_btn.set_valign(gtk::Align::Center);
            close_btn.set_tooltip_text(Some("タブを閉じる (Ctrl+Shift+W)"));
            close_btn.set_visible(true);
            close_btn.set_can_target(true);
            close_btn.set_opacity(1.0);
            {
                let cb = Rc::clone(&self.callbacks.on_close_page);
                let p = page.clone();
                close_btn.connect_clicked(move |_| cb(p.clone()));
            }

            // Middle-click on tab closes it.
            {
                let mid = gtk::GestureClick::new();
                mid.set_button(2);
                let cb = Rc::clone(&self.callbacks.on_close_page);
                let p = page.clone();
                mid.connect_pressed(move |_, _, _, _| cb(p.clone()));
                pill.add_controller(mid);
            }

            // Right-click opens tab context menu.
            {
                let rc = gtk::GestureClick::new();
                rc.set_button(3);
                let weak = Rc::downgrade(self);
                let pill_weak = pill.downgrade();
                let p = page.clone();
                rc.connect_pressed(move |_, _, x, y| {
                    let (Some(tb), Some(anchor)) = (weak.upgrade(), pill_weak.upgrade()) else {
                        return;
                    };
                    tb.show_context_menu(anchor.upcast_ref(), x, y, &p);
                });
                pill.add_controller(rc);
            }

            pill.append(&title_btn);
            pill.append(&close_btn);
            self.tabs_box.append(&pill);

            items.push(TabItem {
                page,
                pill,
                title_btn,
                title_label,
                close_btn,
            });
        }
    }

    pub fn sync_state(&self) {
        let n = self.tab_view.n_pages();
        self.update_visibility(n);
        let selected = self.tab_view.selected_page();

        for item in self.items.borrow().iter() {
            let is_active = selected.as_ref() == Some(&item.page) || item.page.is_selected();
            if is_active {
                item.pill.add_css_class("is-active");
            } else {
                item.pill.remove_css_class("is-active");
            }
            let title_text = item.page.title();
            if item.title_label.text() != title_text {
                item.title_label.set_text(&title_text);
            }
            let tip = item
                .page
                .tooltip()
                .filter(|t| !t.is_empty())
                .unwrap_or(title_text);
            item.title_btn.set_tooltip_text(Some(&tip));
        }
    }

    fn show_context_menu(&self, anchor: &gtk::Widget, x: f64, y: f64, page: &adw::TabPage) {
        let popover = gtk::Popover::new();
        popover.set_parent(anchor);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.set_has_arrow(false);

        let bx = gtk::Box::new(gtk::Orientation::Vertical, 2);
        bx.set_margin_top(4);
        bx.set_margin_bottom(4);
        bx.set_margin_start(4);
        bx.set_margin_end(4);

        let mut actions: Vec<(&str, Box<dyn Fn()>)> = vec![
            ("新しいタブ", {
                let cb = Rc::clone(&self.callbacks.on_new_tab);
                Box::new(move || cb())
            }),
            ("このタブを閉じる", {
                let cb = Rc::clone(&self.callbacks.on_close_page);
                let p = page.clone();
                Box::new(move || cb(p.clone()))
            }),
        ];
        if self.tab_view.n_pages() > 1 {
            actions.push((
                "他のタブをすべて閉じる",
                {
                    let cb = Rc::clone(&self.callbacks.on_close_other_pages);
                    let p = page.clone();
                    Box::new(move || cb(p.clone()))
                },
            ));
        }

        for (label, handler) in actions {
            let lbl = gtk::Label::new(Some(label));
            lbl.set_xalign(0.0);
            lbl.set_halign(gtk::Align::Start);
            let btn = gtk::Button::new();
            btn.set_child(Some(&lbl));
            btn.set_hexpand(true);
            btn.add_css_class("flat");
            let p_pop = popover.clone();
            btn.connect_clicked(move |_| {
                p_pop.popdown();
                handler();
            });
            bx.append(&btn);
        }

        popover.set_child(Some(&bx));
        let p_clean = popover.clone();
        popover.connect_closed(move |_| {
            p_clean.unparent();
        });
        popover.popup();
    }
}

pub fn self_check_tabbar() -> Result<(), String> {
    let tv = adw::TabView::new();
    tv.connect_close_page(|_, _| glib::Propagation::Proceed);

    let tb = TerminalTabBar::new(
        &tv,
        false,
        TabBarCallbacks {
            on_select_page: {
                let tv_c = tv.clone();
                Rc::new(move |p| tv_c.set_selected_page(&p))
            },
            on_close_page: {
                let tv_c = tv.clone();
                Rc::new(move |p| tv_c.close_page(&p))
            },
            on_close_other_pages: {
                let tv_c = tv.clone();
                Rc::new(move |p| tv_c.close_other_pages(&p))
            },
            on_new_tab: Rc::new(|| {}),
        },
    );

    let b1 = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let b2 = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let page1 = tv.append(&b1);
    page1.set_title("tab-1");
    let page2 = tv.append(&b2);
    page2.set_title("tab-2");
    tv.set_selected_page(&page2);
    tb.sync_state();

    if !tb.root.is_visible() {
        return Err("tabbar root is not visible".into());
    }
    let close_first_btn = {
        let items = tb.items.borrow();
        if items.len() != 2 {
            return Err(format!("expected 2 tab items, got {}", items.len()));
        }
        for (idx, item) in items.iter().enumerate() {
            if !item.close_btn.is_visible() {
                return Err(format!("tab {idx} close button is not visible"));
            }
            if !item.close_btn.can_target() {
                return Err(format!("tab {idx} close button cannot receive pointer target"));
            }
            if item.close_btn.opacity() < 0.99 {
                return Err(format!("tab {idx} close button opacity < 0.99"));
            }
        }
        if items[0].pill.has_css_class("is-active") {
            return Err("inactive tab-1 unexpectedly has is-active".into());
        }
        if !items[1].pill.has_css_class("is-active") {
            return Err("active tab-2 missing is-active".into());
        }
        items[0].close_btn.clone()
    };

    close_first_btn.emit_clicked();
    if tv.n_pages() != 1 {
        return Err(format!("expected 1 page after closing inactive tab, got {}", tv.n_pages()));
    }
    if tv.selected_page().as_ref() != Some(&page2) {
        return Err("selected page changed unexpectedly after closing inactive tab".into());
    }
    if tb.items.borrow().len() != 1 {
        return Err(format!("expected 1 tab item after close, got {}", tb.items.borrow().len()));
    }

    page2.set_title("updated-tab-2");
    tb.sync_state();
    let updated_text = tb.items.borrow()[0].title_label.text().to_string();
    if updated_text != "updated-tab-2" {
        return Err(format!("sync_state did not update title in place: {updated_text}"));
    }

    Ok(())
}
