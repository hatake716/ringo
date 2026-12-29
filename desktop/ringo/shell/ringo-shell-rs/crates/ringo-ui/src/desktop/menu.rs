//! Authentic macOS Liquid Glass context menu overlay (`Layer::Overlay`, namespace
//! `"ringo-desktop-menu"`) with cascading submenus, checkmarks, shortcuts,
//! frosted blurred wallpaper backdrop, click-outside dismissal, Escape handling,
//! and single-click right-click repositioning.

use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::glass::{make_glass_backdrop, GlassBackdropCache};

const MENU_RADIUS: f64 = 12.0;
const MIN_MENU_WIDTH: i32 = 224;
const SCREEN_PAD: f64 = 8.0;

pub enum MenuEntry {
    Action {
        label: String,
        shortcut: Option<String>,
        checked: bool,
        enabled: bool,
        destructive: bool,
        on_activate: Rc<dyn Fn()>,
    },
    Submenu {
        label: String,
        enabled: bool,
        children: Vec<MenuEntry>,
    },
    Separator,
}

impl MenuEntry {
    pub fn action(label: impl Into<String>, on_activate: impl Fn() + 'static) -> Self {
        Self::Action {
            label: label.into(),
            shortcut: None,
            checked: false,
            enabled: true,
            destructive: false,
            on_activate: Rc::new(on_activate),
        }
    }

    pub fn action_with_opts(
        label: impl Into<String>,
        shortcut: Option<&str>,
        checked: bool,
        enabled: bool,
        destructive: bool,
        on_activate: impl Fn() + 'static,
    ) -> Self {
        Self::Action {
            label: label.into(),
            shortcut: shortcut.map(ToOwned::to_owned),
            checked,
            enabled,
            destructive,
            on_activate: Rc::new(on_activate),
        }
    }

    pub fn submenu(label: impl Into<String>, enabled: bool, children: Vec<MenuEntry>) -> Self {
        Self::Submenu {
            label: label.into(),
            enabled,
            children,
        }
    }
}

/// Reusable `Layer::Overlay` full-screen menu host so macOS context menus always
/// render above every application window, never clip on monitor edges, support
/// instant cascading submenus, and close cleanly on outside click or Escape.
#[derive(Clone)]
pub struct ContextMenuOverlay {
    inner: Rc<ContextMenuInner>,
}

struct ContextMenuInner {
    window: gtk::ApplicationWindow,
    stage: gtk::Fixed,
    glass_cache: GlassBackdropCache,
    open: Cell<bool>,
    mon_dims: Cell<(f64, f64)>,
    primary_box: RefCell<Option<gtk::Widget>>,
    submenu_box: RefCell<Option<gtk::Widget>>,
    active_sub_btn: RefCell<Option<gtk::Button>>,
    reopen_cb: RefCell<Option<Rc<dyn Fn(f64, f64)>>>,
}

impl ContextMenuOverlay {
    pub fn new(app: &gtk::Application, glass_cache: GlassBackdropCache) -> Self {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .decorated(false)
            .resizable(true)
            .css_classes(["ringo-layer", "ringo-ctx-backdrop"])
            .build();

        window.init_layer_shell();
        window.set_layer(Layer::Overlay);
        window.set_namespace(Some("ringo-desktop-menu"));
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Bottom, true);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Right, true);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::None);

        let stage = gtk::Fixed::new();
        stage.set_hexpand(true);
        stage.set_vexpand(true);
        window.set_child(Some(&stage));
        window.set_visible(false);

        let inner = Rc::new(ContextMenuInner {
            window,
            stage,
            glass_cache,
            open: Cell::new(false),
            mon_dims: Cell::new((1920.0, 1080.0)),
            primary_box: RefCell::new(None),
            submenu_box: RefCell::new(None),
            active_sub_btn: RefCell::new(None),
            reopen_cb: RefCell::new(None),
        });

        let me = Self { inner };
        me.wire_controllers();
        me
    }

    fn wire_controllers(&self) {
        // Left-click outside the menu dismisses it immediately.
        let lclick = gtk::GestureClick::builder().button(1).build();
        let me_l = self.clone();
        lclick.connect_pressed(move |_, _, x, y| {
            if me_l.is_stage_background(x, y) {
                me_l.close();
            }
        });
        self.inner.stage.add_controller(lclick);

        // Middle-click outside dismisses too.
        let mclick = gtk::GestureClick::builder().button(2).build();
        let me_m = self.clone();
        mclick.connect_pressed(move |_, _, x, y| {
            if me_m.is_stage_background(x, y) {
                me_m.close();
            }
        });
        self.inner.stage.add_controller(mclick);

        // Right-click outside immediately closes and reopens at the new cursor position (macOS behavior).
        let rclick = gtk::GestureClick::builder().button(3).build();
        let me_r = self.clone();
        rclick.connect_pressed(move |_, _, x, y| {
            if me_r.is_stage_background(x, y) {
                let cb = me_r.inner.reopen_cb.borrow().clone();
                me_r.close();
                if let Some(reopen) = cb {
                    glib::idle_add_local_once(move || reopen(x, y));
                }
            }
        });
        self.inner.stage.add_controller(rclick);

        // Escape key dismisses immediately.
        let key = gtk::EventControllerKey::new();
        let me_k = self.clone();
        key.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gdk::Key::Escape {
                me_k.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.inner.window.add_controller(key);
    }

    fn is_stage_background(&self, x: f64, y: f64) -> bool {
        match self.inner.stage.pick(x, y, gtk::PickFlags::DEFAULT) {
            None => true,
            Some(w) => w == *self.inner.stage.upcast_ref::<gtk::Widget>(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.inner.open.get()
    }

    /// Returns `(min_w, min_h, nat_w, nat_h)` of the active primary menu surface (for smoke tests).
    pub fn primary_preferred_size(&self) -> Option<(i32, i32, i32, i32)> {
        let widget = self.inner.primary_box.borrow().clone()?;
        let (min, nat) = widget.preferred_size();
        Some((min.width(), min.height(), nat.width(), nat.height()))
    }

    pub fn close(&self) {
        self.inner.open.set(false);
        self.clear_submenu();
        let primary = self.inner.primary_box.borrow_mut().take();
        if let Some(w) = primary {
            self.inner.stage.remove(&w);
        }
        self.inner.window.set_keyboard_mode(KeyboardMode::None);
        self.inner.window.set_visible(false);
    }

    fn clear_submenu(&self) {
        let active_btn = self.inner.active_sub_btn.borrow_mut().take();
        if let Some(btn) = active_btn {
            btn.remove_css_class("submenu-open");
        }
        let submenu = self.inner.submenu_box.borrow_mut().take();
        if let Some(w) = submenu {
            self.inner.stage.remove(&w);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &self,
        monitor: &gdk::Monitor,
        mon_w: f64,
        mon_h: f64,
        click_x: f64,
        click_y: f64,
        entries: Vec<MenuEntry>,
        on_right_click_elsewhere: Option<Rc<dyn Fn(f64, f64)>>,
    ) {
        self.close();
        let mw = mon_w.max(320.0);
        let mh = mon_h.max(240.0);
        self.inner.mon_dims.set((mw, mh));
        *self.inner.reopen_cb.borrow_mut() = on_right_click_elsewhere;

        let (est_w, est_h) = estimate_menu_size(&entries);
        let px = clamp_menu_coord(click_x, est_w, mw, SCREEN_PAD);
        let py = clamp_menu_coord(click_y, est_h, mh, 36.0);

        let menu_widget = self.build_menu_surface(entries, px, py, est_w, true);
        self.inner.stage.put(&menu_widget, px, py);
        *self.inner.primary_box.borrow_mut() = Some(menu_widget);

        self.inner.window.set_monitor(Some(monitor));
        self.inner.window.set_keyboard_mode(KeyboardMode::Exclusive);
        self.inner.open.set(true);
        self.inner.window.set_visible(true);
        self.inner.window.present();
    }

    fn build_menu_surface(
        &self,
        entries: Vec<MenuEntry>,
        menu_x: f64,
        menu_y: f64,
        menu_w: f64,
        is_primary: bool,
    ) -> gtk::Widget {
        let (mw, mh) = self.inner.mon_dims.get();
        let backdrop = make_glass_backdrop(
            self.inner.glass_cache.clone(),
            menu_x,
            menu_y,
            mw,
            mh,
            MENU_RADIUS,
        );

        let list = gtk::Box::new(gtk::Orientation::Vertical, 1);
        list.add_css_class("ringo-ctx-menu");
        list.set_size_request(menu_w.round() as i32, -1);

        let mut row_y_offset = 6.0_f64;

        for entry in entries {
            match entry {
                MenuEntry::Separator => {
                    let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                    sep.add_css_class("ringo-menu-sep");
                    list.append(&sep);
                    row_y_offset += 9.0;
                }
                MenuEntry::Action {
                    label,
                    shortcut,
                    checked,
                    enabled,
                    destructive,
                    on_activate,
                } => {
                    let btn = gtk::Button::new();
                    btn.add_css_class("ringo-ctx-item");
                    if destructive {
                        btn.add_css_class("destructive");
                    }
                    if !enabled {
                        btn.add_css_class("disabled");
                    }
                    btn.set_has_frame(false);
                    btn.set_sensitive(enabled);
                    btn.set_halign(gtk::Align::Fill);

                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    let check_lbl = gtk::Label::new(Some(if checked { "✓" } else { "" }));
                    check_lbl.add_css_class("ringo-ctx-check");
                    check_lbl.set_width_chars(2);
                    check_lbl.set_xalign(0.5);
                    row.append(&check_lbl);

                    let text_lbl = gtk::Label::new(Some(&label));
                    text_lbl.set_xalign(0.0);
                    text_lbl.set_hexpand(true);
                    row.append(&text_lbl);

                    if let Some(sc) = shortcut {
                        let sc_lbl = gtk::Label::new(Some(&sc));
                        sc_lbl.add_css_class("ringo-menu-shortcut");
                        row.append(&sc_lbl);
                    }
                    btn.set_child(Some(&row));

                    if is_primary {
                        let motion = gtk::EventControllerMotion::new();
                        let me_h = self.clone();
                        motion.connect_enter(move |_, _, _| {
                            me_h.clear_submenu();
                        });
                        btn.add_controller(motion);
                    }

                    let me_c = self.clone();
                    btn.connect_clicked(move |_| {
                        me_c.close();
                        on_activate();
                    });
                    list.append(&btn);
                    row_y_offset += 29.0;
                }
                MenuEntry::Submenu {
                    label,
                    enabled,
                    children,
                } => {
                    let btn = gtk::Button::new();
                    btn.add_css_class("ringo-ctx-item");
                    if !enabled {
                        btn.add_css_class("disabled");
                    }
                    btn.set_has_frame(false);
                    btn.set_sensitive(enabled);
                    btn.set_halign(gtk::Align::Fill);

                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    let pad = gtk::Label::new(Some(""));
                    pad.add_css_class("ringo-ctx-check");
                    pad.set_width_chars(2);
                    row.append(&pad);

                    let text_lbl = gtk::Label::new(Some(&label));
                    text_lbl.set_xalign(0.0);
                    text_lbl.set_hexpand(true);
                    row.append(&text_lbl);

                    let chevron = gtk::Label::new(Some("▸"));
                    chevron.add_css_class("ringo-ctx-chevron");
                    row.append(&chevron);
                    btn.set_child(Some(&row));

                    let anchor_y = menu_y + row_y_offset - 5.0;
                    let shared_children = Rc::new(RefCell::new(Some(children)));

                    if enabled {
                        let open_sub = {
                            let me_s = self.clone();
                            let btn_s = btn.clone();
                            let ch_cell = shared_children.clone();
                            Rc::new(move || {
                                let Some(items) = ch_cell.borrow().as_ref().map(clone_menu_entries) else {
                                    return;
                                };
                                me_s.open_submenu(&btn_s, menu_x, menu_w, anchor_y, items);
                            })
                        };

                        let motion = gtk::EventControllerMotion::new();
                        let open_hover = open_sub.clone();
                        motion.connect_enter(move |_, _, _| {
                            open_hover();
                        });
                        btn.add_controller(motion);

                        let open_click = open_sub;
                        btn.connect_clicked(move |_| {
                            open_click();
                        });
                    }
                    list.append(&btn);
                    row_y_offset += 29.0;
                }
            }
        }

        let frame = gtk::Overlay::new();
        frame.add_css_class("ringo-ctx-frame");
        frame.set_overflow(gtk::Overflow::Hidden);
        frame.set_child(Some(&backdrop));
        frame.add_overlay(&list);
        frame.set_measure_overlay(&list, true);
        frame.upcast()
    }

    fn open_submenu(
        &self,
        trigger_btn: &gtk::Button,
        parent_x: f64,
        parent_w: f64,
        anchor_y: f64,
        children: Vec<MenuEntry>,
    ) {
        self.clear_submenu();
        trigger_btn.add_css_class("submenu-open");
        *self.inner.active_sub_btn.borrow_mut() = Some(trigger_btn.clone());

        let (mw, mh) = self.inner.mon_dims.get();
        let (sub_w, sub_h) = estimate_menu_size(&children);

        // Open to the right of the parent menu; flip left if near the right edge.
        let right_x = parent_x + parent_w - 4.0;
        let sub_x = if right_x + sub_w + SCREEN_PAD <= mw {
            right_x
        } else {
            (parent_x - sub_w + 4.0).max(SCREEN_PAD)
        };
        let sub_y = clamp_menu_coord(anchor_y, sub_h, mh, 36.0);

        let sub_widget = self.build_menu_surface(children, sub_x, sub_y, sub_w, false);
        self.inner.stage.put(&sub_widget, sub_x, sub_y);
        *self.inner.submenu_box.borrow_mut() = Some(sub_widget);
    }
}

fn clone_menu_entries(entries: &Vec<MenuEntry>) -> Vec<MenuEntry> {
    entries
        .iter()
        .map(|e| match e {
            MenuEntry::Separator => MenuEntry::Separator,
            MenuEntry::Action {
                label,
                shortcut,
                checked,
                enabled,
                destructive,
                on_activate,
            } => MenuEntry::Action {
                label: label.clone(),
                shortcut: shortcut.clone(),
                checked: *checked,
                enabled: *enabled,
                destructive: *destructive,
                on_activate: Rc::clone(on_activate),
            },
            MenuEntry::Submenu {
                label,
                enabled,
                children,
            } => MenuEntry::Submenu {
                label: label.clone(),
                enabled: *enabled,
                children: clone_menu_entries(children),
            },
        })
        .collect()
}

pub fn estimate_menu_size(entries: &[MenuEntry]) -> (f64, f64) {
    let mut max_chars = 14usize;
    let mut height = 12.0_f64;
    for e in entries {
        match e {
            MenuEntry::Separator => height += 9.0,
            MenuEntry::Action {
                label, shortcut, ..
            } => {
                let sc_len = shortcut.as_ref().map(|s| s.chars().count() + 4).unwrap_or(0);
                let c_len = label.chars().count() * 2 + sc_len;
                max_chars = max_chars.max(c_len);
                height += 29.0;
            }
            MenuEntry::Submenu { label, .. } => {
                let c_len = label.chars().count() * 2 + 4;
                max_chars = max_chars.max(c_len);
                height += 29.0;
            }
        }
    }
    let width = ((max_chars as f64) * 7.6 + 54.0).clamp(MIN_MENU_WIDTH as f64, 340.0);
    (width.round(), height.round())
}

pub fn clamp_menu_coord(pos: f64, size: f64, limit: f64, min_margin: f64) -> f64 {
    let max_pos = (limit - size - SCREEN_PAD).max(min_margin);
    pos.clamp(min_margin, max_pos).round()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_menu_inside_screen_bounds() {
        assert_eq!(clamp_menu_coord(1850.0, 240.0, 1920.0, 8.0), 1672.0);
        assert_eq!(clamp_menu_coord(10.0, 420.0, 1080.0, 36.0), 36.0);
        assert_eq!(clamp_menu_coord(950.0, 300.0, 1080.0, 36.0), 772.0);
    }
}
