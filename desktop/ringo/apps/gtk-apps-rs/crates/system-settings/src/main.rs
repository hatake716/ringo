//! macOS-style System Settings (`org.nixos.SystemSettings`).

mod accent;
mod accounts;
mod appearance;
mod applications;
mod bluetooth;
mod chrome;
mod displays;
mod goa;
mod helpers;
mod keyboard;
mod manual_themes;
mod menubar;
mod network;
mod notch_config;
mod notifications;
mod power;
mod printers;
mod schema;
mod screen_time;
mod software_update;
mod sound;
mod sp_mode;
mod style;
mod system;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use glib::clone;

use crate::schema::{CustomPageKind, INITIAL_PANEL, PANELS, PanelContent, PanelDef, RowDef, SIDEBAR_ORDER};

pub const APP_ID: &str = "org.nixos.SystemSettings";

/// macOS System Settings のサイドバー幅 (215pt) に合わせたシェル幅
/// (左パディング 8px + フローティングカード本体 224px)。
const SIDEBAR_WIDTH: i32 = 232;

struct RowBuilder {
    settings: RefCell<HashMap<&'static str, gio::Settings>>,
}

impl RowBuilder {
    fn new() -> Self {
        Self {
            settings: RefCell::new(HashMap::new()),
        }
    }

    fn get(&self, schema_id: &'static str) -> Option<gio::Settings> {
        if let Some(s) = self.settings.borrow().get(schema_id) {
            return Some(s.clone());
        }
        let s = helpers::try_settings(schema_id)?;
        self.settings.borrow_mut().insert(schema_id, s.clone());
        Some(s)
    }

    fn build(&self, row: &RowDef) -> Option<gtk::Widget> {
        match row {
            RowDef::Bool {
                schema,
                key,
                title,
                subtitle,
            } => {
                let s = self.get(schema)?;
                Some(self.build_bool(&s, key, title, *subtitle))
            }
            RowDef::Enum {
                schema,
                key,
                title,
                subtitle,
                choices,
            } => {
                let s = self.get(schema)?;
                Some(self.build_enum(&s, key, title, *subtitle, choices))
            }
            RowDef::Range {
                schema,
                key,
                title,
                subtitle,
                lo,
                hi,
                step,
                digits,
            } => {
                let s = self.get(schema)?;
                Some(self.build_range(&s, key, title, *subtitle, *lo, *hi, *step, *digits))
            }
            RowDef::Int {
                schema,
                key,
                title,
                subtitle,
                lo,
                hi,
                step,
            } => {
                let s = self.get(schema)?;
                Some(self.build_int(&s, key, title, *subtitle, *lo, *hi, *step))
            }
        }
    }

    fn build_bool(
        &self,
        settings: &gio::Settings,
        key: &str,
        title: &str,
        subtitle: Option<&str>,
    ) -> gtk::Widget {
        let row = adw::SwitchRow::builder().title(title).build();
        if let Some(sub) = subtitle {
            row.set_subtitle(sub);
        }
        settings
            .bind(key, &row, "active")
            .flags(gio::SettingsBindFlags::DEFAULT)
            .build();
        row.upcast()
    }

    fn build_enum(
        &self,
        settings: &gio::Settings,
        key: &'static str,
        title: &str,
        subtitle: Option<&str>,
        choices: &'static [schema::StrChoice],
    ) -> gtk::Widget {
        let labels: Vec<&str> = choices.iter().map(|c| c.label).collect();
        let row = adw::ComboRow::builder().title(title).build();
        if let Some(sub) = subtitle {
            row.set_subtitle(sub);
        }
        row.set_model(Some(&gtk::StringList::new(&labels)));

        let cur = settings.string(key);
        if let Some(pos) = choices.iter().position(|c| c.value == cur.as_str()) {
            row.set_selected(pos as u32);
        }

        let settings_sel = settings.clone();
        row.connect_selected_notify(move |combo| {
            if let Some(choice) = choices.get(combo.selected() as usize) {
                let _ = settings_sel.set_string(key, choice.value);
            }
        });

        let row_weak = row.downgrade();
        settings.connect_changed(Some(key), move |s, k| {
            let Some(combo) = row_weak.upgrade() else {
                return;
            };
            let val = s.string(k);
            if let Some(pos) = choices.iter().position(|c| c.value == val.as_str()) {
                let pos_u32 = pos as u32;
                if combo.selected() != pos_u32 {
                    combo.set_selected(pos_u32);
                }
            }
        });

        row.upcast()
    }

    #[allow(clippy::too_many_arguments)]
    fn build_range(
        &self,
        settings: &gio::Settings,
        key: &str,
        title: &str,
        subtitle: Option<&str>,
        lo: f64,
        hi: f64,
        step: f64,
        digits: u32,
    ) -> gtk::Widget {
        let row = adw::ActionRow::builder().title(title).build();
        if let Some(sub) = subtitle {
            row.set_subtitle(sub);
        }
        let p = digits as usize;
        let range_tip = format!("範囲: {lo:.p$} 〜 {hi:.p$}");

        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, lo, hi, step);
        helpers::disable_scale_scroll(&scale);
        scale.set_draw_value(false);
        scale.set_digits(digits as i32);
        scale.set_hexpand(false);
        scale.set_size_request(132, -1);
        scale.set_valign(gtk::Align::Center);
        scale.set_tooltip_text(Some(&range_tip));
        scale.add_css_class("settings-range-scale");

        let entry = gtk::SpinButton::with_range(lo, hi, step);
        entry.set_digits(digits);
        entry.set_numeric(true);
        entry.set_width_chars(4);
        entry.set_max_width_chars(5);
        entry.set_valign(gtk::Align::Center);
        entry.set_tooltip_text(Some(&range_tip));
        entry.add_css_class("settings-range-spin");

        settings
            .bind(key, &scale.adjustment(), "value")
            .flags(gio::SettingsBindFlags::DEFAULT)
            .build();
        settings
            .bind(key, &entry.adjustment(), "value")
            .flags(gio::SettingsBindFlags::DEFAULT)
            .build();

        let controls = app_common::make_box(false, 8, "settings-range-controls");
        controls.set_valign(gtk::Align::Center);
        controls.append(&scale);
        controls.append(&entry);
        row.add_suffix(&controls);
        row.upcast()
    }

    #[allow(clippy::too_many_arguments)]
    fn build_int(
        &self,
        settings: &gio::Settings,
        key: &str,
        title: &str,
        subtitle: Option<&str>,
        lo: f64,
        hi: f64,
        step: f64,
    ) -> gtk::Widget {
        let row = adw::SpinRow::with_range(lo, hi, step);
        row.set_title(title);
        if let Some(sub) = subtitle {
            row.set_subtitle(sub);
        }
        row.set_digits(0);
        settings
            .bind(key, &row, "value")
            .flags(gio::SettingsBindFlags::DEFAULT)
            .build();
        row.upcast()
    }
}

#[derive(Clone)]
struct SidebarEntry {
    row: gtk::ListBoxRow,
    panel_id: &'static str,
    search_text: String,
}

struct WindowState {
    window: adw::ApplicationWindow,
    list: gtk::ListBox,
    sidebar_scroller: gtk::ScrolledWindow,
    profile_card: gtk::Button,
    search: gtk::SearchEntry,
    empty_search: gtk::Label,
    stack: gtk::Stack,
    content_title: gtk::Label,
    back_btn: gtk::Button,
    forward_btn: gtk::Button,
    builder: RowBuilder,
    sidebar_entries: RefCell<Vec<SidebarEntry>>,
    history: RefCell<Vec<&'static str>>,
    history_index: Cell<isize>,
    navigating: Cell<bool>,
}

impl WindowState {
    fn build_sidebar_row(&self, panel: &'static PanelDef) -> SidebarEntry {
        let box_w = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        box_w.set_margin_top(4);
        box_w.set_margin_bottom(4);
        box_w.set_margin_start(6);
        box_w.set_margin_end(6);

        let icon = gtk::Image::from_icon_name(panel.icon);
        icon.set_pixel_size(18);
        icon.add_css_class("settings-sidebar-icon");
        box_w.append(&icon);

        let lbl = app_common::make_label(panel.title, "settings-sidebar-label", false, false, true);
        lbl.set_hexpand(true);
        lbl.set_max_width_chars(1);
        box_w.append(&lbl);

        let row = gtk::ListBoxRow::new();
        row.add_css_class("settings-sidebar-row");
        row.set_child(Some(&box_w));

        let mut terms: Vec<&str> = vec![panel.title, panel.id];
        if let PanelContent::Groups(groups) = panel.content {
            for g in groups {
                terms.push(g.title);
                if let Some(desc) = g.description {
                    terms.push(desc);
                }
                for item in g.rows {
                    match item {
                        RowDef::Bool { key, title, subtitle, .. }
                        | RowDef::Enum { key, title, subtitle, .. }
                        | RowDef::Range { key, title, subtitle, .. }
                        | RowDef::Int { key, title, subtitle, .. } => {
                            terms.push(title);
                            if let Some(s) = subtitle {
                                terms.push(s);
                            }
                            terms.push(key);
                        }
                    }
                }
            }
        }
        let aliases = schema::search_aliases(panel.id);
        if !aliases.is_empty() {
            terms.push(aliases);
        }
        let search_text = helpers::normalize_search(&terms.join(" "));

        SidebarEntry {
            row,
            panel_id: panel.id,
            search_text,
        }
    }

    fn scroll_sidebar_to(&self, row: &gtk::ListBoxRow) {
        let scroller = self.sidebar_scroller.clone();
        let row_c = row.clone();
        glib::idle_add_local_once(move || {
            if let Some(vp) = scroller.child().and_downcast::<gtk::Viewport>() {
                vp.scroll_to(&row_c, None::<gtk::ScrollInfo>);
            }
        });
    }

    fn row_for_panel(&self, panel_id: &str) -> Option<gtk::ListBoxRow> {
        self.sidebar_entries
            .borrow()
            .iter()
            .find(|e| e.panel_id == panel_id)
            .map(|e| e.row.clone())
    }

    fn panel_for_row(&self, row: &gtk::ListBoxRow) -> Option<&'static str> {
        self.sidebar_entries
            .borrow()
            .iter()
            .find(|e| &e.row == row)
            .map(|e| e.panel_id)
    }

    fn filter_row(&self, row: &gtk::ListBoxRow) -> bool {
        let query = helpers::normalize_search(self.search.text().as_str());
        let terms: Vec<&str> = query.split_whitespace().collect();
        if terms.is_empty() {
            return true;
        }
        let entries = self.sidebar_entries.borrow();
        let Some(entry) = entries.iter().find(|e| &e.row == row) else {
            return true;
        };
        terms.iter().all(|term| entry.search_text.contains(term))
    }

    fn search_changed(&self) {
        let query = helpers::normalize_search(self.search.text().as_str());
        let is_empty = query.trim().is_empty();
        self.profile_card.set_visible(is_empty);
        self.list.invalidate_filter();
        self.list.invalidate_headers();
        let mut found = false;
        let mut index = 0;
        while let Some(row) = self.list.row_at_index(index) {
            if self.filter_row(&row) {
                found = true;
                break;
            }
            index += 1;
        }
        self.empty_search.set_visible(!found);
    }

    fn activate_search(&self) {
        let mut index = 0;
        while let Some(row) = self.list.row_at_index(index) {
            if self.filter_row(&row) {
                self.list.select_row(Some(&row));
                return;
            }
            index += 1;
        }
    }

    fn build_panel(&self, panel: &'static PanelDef) -> gtk::Widget {
        match panel.content {
            PanelContent::Custom(kind) => build_custom_page(kind).upcast(),
            PanelContent::Groups(groups) => {
                let page = adw::PreferencesPage::new();
                for group in groups {
                    let adw_group = adw::PreferencesGroup::builder().title(group.title).build();
                    if let Some(desc) = group.description {
                        adw_group.set_description(Some(desc));
                    }
                    let mut added = false;
                    for row in group.rows {
                        if let Some(widget) = self.builder.build(row) {
                            adw_group.add(&widget);
                            added = true;
                        }
                    }
                    if added {
                        page.add(&adw_group);
                    }
                }
                page.upcast()
            }
        }
    }

    fn show_panel(&self, panel_id: &'static str) {
        let Some(panel) = schema::find_panel(panel_id) else {
            return;
        };
        if self.stack.child_by_name(panel_id).is_none() {
            let child = self.build_panel(panel);
            self.stack.add_named(&child, Some(panel_id));
        }
        self.stack.set_visible_child_name(panel_id);
        self.content_title.set_label(panel.title);

        if !self.navigating.get() {
            let mut history = self.history.borrow_mut();
            let idx = self.history_index.get();
            let same = idx >= 0 && history.get(idx as usize).copied() == Some(panel_id);
            if !same {
                let keep_len = if idx < 0 { 0 } else { (idx + 1) as usize };
                history.truncate(keep_len);
                history.push(panel_id);
                self.history_index.set((history.len() - 1) as isize);
            }
        }
        let idx = self.history_index.get();
        let len = self.history.borrow().len() as isize;
        self.back_btn.set_sensitive(idx > 0);
        self.forward_btn.set_sensitive(idx + 1 < len);
    }

    fn navigate(&self, delta: isize) {
        let index = self.history_index.get() + delta;
        let len = self.history.borrow().len() as isize;
        if index < 0 || index >= len {
            return;
        }
        let target_id = self.history.borrow()[index as usize];
        self.history_index.set(index);
        self.navigating.set(true);
        self.search.set_text("");
        self.list.invalidate_filter();
        if let Some(row) = self.row_for_panel(target_id) {
            self.list.select_row(Some(&row));
        }
        self.navigating.set(false);
    }

    fn select_first_panel(&self) {
        let last = schema::load_last_panel();
        let row = last
            .as_deref()
            .and_then(|id| self.row_for_panel(id))
            .or_else(|| self.row_for_panel(INITIAL_PANEL))
            .or_else(|| {
                SIDEBAR_ORDER
                    .iter()
                    .find_map(|id| self.row_for_panel(id))
            });
        if let Some(r) = row {
            self.list.select_row(Some(&r));
        }
    }
}

fn build_custom_page(kind: CustomPageKind) -> gtk::Box {
    match kind {
        CustomPageKind::Accounts => accounts::build_accounts_page(),
        CustomPageKind::Printers => printers::build_printers_page(),
        CustomPageKind::Applications => applications::build_applications_page(),
        CustomPageKind::Wifi => network::build_wifi_page(),
        CustomPageKind::Network => network::build_network_page(),
        CustomPageKind::Bluetooth => bluetooth::build_bluetooth_page(),
        CustomPageKind::Appearance => appearance::build_appearance_page(),
        CustomPageKind::MenuBar => menubar::build_menubar_page(),
        CustomPageKind::AppNotifications => notifications::build_app_notifications_page(),
        CustomPageKind::Sound => sound::build_sound_page(),
        CustomPageKind::Displays => displays::build_displays_page(),
        CustomPageKind::Keyboard => keyboard::build_keyboard_page(),
        CustomPageKind::System => system::build_system_page(),
        CustomPageKind::SoftwareUpdate => software_update::build_software_update_page(),
        CustomPageKind::Power => power::build_power_page(),
    }
}

fn create_window(app: &adw::Application) -> Rc<WindowState> {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("システム設定")
        .default_width(940)
        .default_height(680)
        .decorated(false)
        .build();
    window.set_size_request(760, 520);
    window.add_css_class("macos-system-settings");
    window.remove_css_class("background");

    let list = gtk::ListBox::new();
    list.add_css_class("settings-sidebar-list");
    list.set_selection_mode(gtk::SelectionMode::Single);

    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("検索"));
    search.set_tooltip_text(Some("設定を検索 (Ctrl+F)"));
    search.set_hexpand(true);
    search.set_width_chars(1);
    search.set_max_width_chars(1);
    search.add_css_class("settings-search");

    let empty_search = gtk::Label::new(Some("一致する設定がありません"));
    empty_search.set_visible(false);
    empty_search.set_wrap(true);
    empty_search.set_xalign(0.0);
    empty_search.set_max_width_chars(1);
    empty_search.add_css_class("settings-empty");

    let sidebar_header_bar = app_common::make_box(false, 0, "settings-sidebar-header");
    sidebar_header_bar.append(&chrome::build_traffic_lights(&window));
    let sidebar_header_handle = gtk::WindowHandle::new();
    sidebar_header_handle.set_child(Some(&sidebar_header_bar));

    let state_slot: Rc<RefCell<Option<Rc<WindowState>>>> = Rc::new(RefCell::new(None));
    let profile_card = chrome::build_profile_card(clone!(
        #[strong]
        state_slot,
        move || {
            if let Some(st) = state_slot.borrow().as_ref() {
                st.search.set_text("");
                if let Some(row) = st.row_for_panel("system") {
                    st.list.select_row(Some(&row));
                }
            }
        }
    ));

    let sidebar_scroll_box = app_common::make_box(true, 0, "settings-sidebar-scroll-content");
    sidebar_scroll_box.append(&profile_card);
    sidebar_scroll_box.append(&empty_search);
    sidebar_scroll_box.append(&list);

    let scroller = gtk::ScrolledWindow::new();
    scroller.add_css_class("settings-sidebar-scroller");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_vexpand(true);
    scroller.set_child(Some(&sidebar_scroll_box));

    let sidebar_card = app_common::make_box(true, 0, "settings-sidebar");
    sidebar_card.set_vexpand(true);
    sidebar_card.append(&sidebar_header_handle);
    sidebar_card.append(&search);
    sidebar_card.append(&scroller);

    let sidebar_shell = app_common::make_box(true, 0, "settings-sidebar-shell");
    sidebar_shell.set_width_request(SIDEBAR_WIDTH);
    sidebar_shell.set_hexpand(false);
    sidebar_shell.append(&sidebar_card);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_transition_duration(110);

    let content_title =
        app_common::make_label("システム設定", "settings-content-title", false, false, true);
    content_title.set_xalign(0.0);
    content_title.set_hexpand(true);
    content_title.set_margin_start(12);

    let back_btn = gtk::Button::from_icon_name("go-previous-symbolic");
    back_btn.set_tooltip_text(Some("戻る (Alt+←)"));
    back_btn.set_sensitive(false);

    let forward_btn = gtk::Button::from_icon_name("go-next-symbolic");
    forward_btn.set_tooltip_text(Some("進む (Alt+→)"));
    forward_btn.set_sensitive(false);

    let nav_capsule = chrome::build_nav_capsule(&back_btn, &forward_btn);

    let content_bar = app_common::make_box(false, 0, "settings-content-header");
    content_bar.append(&nav_capsule);
    content_bar.append(&content_title);
    let content_handle = gtk::WindowHandle::new();
    content_handle.set_child(Some(&content_bar));

    let content_pane = app_common::make_box(true, 0, "settings-content-pane");
    content_pane.set_hexpand(true);
    content_pane.set_vexpand(true);
    content_pane.append(&content_handle);
    content_pane.append(&stack);

    let shell = app_common::make_box(false, 0, "settings-shell");
    shell.append(&sidebar_shell);
    shell.append(&content_pane);
    window.set_content(Some(&shell));

    let state = Rc::new(WindowState {
        window: window.clone(),
        list: list.clone(),
        sidebar_scroller: scroller.clone(),
        profile_card,
        search: search.clone(),
        empty_search,
        stack,
        content_title,
        back_btn: back_btn.clone(),
        forward_btn: forward_btn.clone(),
        builder: RowBuilder::new(),
        sidebar_entries: RefCell::new(Vec::new()),
        history: RefCell::new(Vec::new()),
        history_index: Cell::new(-1),
        navigating: Cell::new(false),
    });
    *state_slot.borrow_mut() = Some(Rc::clone(&state));

    for &entry_id in SIDEBAR_ORDER {
        if let Some(panel) = schema::find_panel(entry_id) {
            let entry = state.build_sidebar_row(panel);
            list.append(&entry.row);
            state.sidebar_entries.borrow_mut().push(entry);
        } else {
            eprintln!("サイドバーの並びに知らない id がある: {entry_id}");
        }
    }

    list.set_filter_func(clone!(
        #[strong]
        state,
        move |row| state.filter_row(row)
    ));

    list.set_header_func(clone!(
        #[strong]
        state,
        move |row, before| {
            if before.is_none() || !state.search.text().trim().is_empty() {
                row.set_header(None::<&gtk::Widget>);
                return;
            }
            let starts_group = state
                .panel_for_row(row)
                .is_some_and(|id| chrome::SIDEBAR_GROUP_STARTS.contains(&id));
            if starts_group {
                let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                sep.add_css_class("settings-sidebar-sep");
                row.set_header(Some(&sep));
            } else {
                row.set_header(None::<&gtk::Widget>);
            }
        }
    ));

    list.connect_row_selected(clone!(
        #[strong]
        state,
        move |_, row| {
            let Some(r) = row else {
                return;
            };
            if let Some(panel_id) = state.panel_for_row(r) {
                state.scroll_sidebar_to(r);
                state.show_panel(panel_id);
                schema::save_last_panel(panel_id);
            }
        }
    ));

    search.connect_search_changed(clone!(
        #[strong]
        state,
        move |_| state.search_changed()
    ));
    search.connect_activate(clone!(
        #[strong]
        state,
        move |_| state.activate_search()
    ));
    search.connect_stop_search(|entry| entry.set_text(""));

    back_btn.connect_clicked(clone!(
        #[strong]
        state,
        move |_| state.navigate(-1)
    ));
    forward_btn.connect_clicked(clone!(
        #[strong]
        state,
        move |_| state.navigate(1)
    ));

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(clone!(
        #[strong]
        state,
        move |_, keyval, _, mods| {
            if mods.contains(gtk::gdk::ModifierType::CONTROL_MASK) && keyval == gtk::gdk::Key::f {
                state.search.grab_focus();
                return glib::Propagation::Stop;
            }
            if mods.contains(gtk::gdk::ModifierType::ALT_MASK) {
                if keyval == gtk::gdk::Key::Left {
                    state.navigate(-1);
                    return glib::Propagation::Stop;
                }
                if keyval == gtk::gdk::Key::Right {
                    state.navigate(1);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        }
    ));
    window.add_controller(keys);

    state
}

thread_local! {
    static STYLE_PROVIDERS: RefCell<HashMap<usize, gtk::CssProvider>> = RefCell::new(HashMap::new());
}

fn load_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let key = display.as_ptr() as usize;
    let already_installed = STYLE_PROVIDERS.with(|map| map.borrow().contains_key(&key));
    if !already_installed {
        let provider = gtk::CssProvider::new();
        common_glass::bind_color_scheme(&display, &provider);
        provider.load_from_string(style::STYLE_CSS);
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        STYLE_PROVIDERS.with(|map| {
            map.borrow_mut().insert(key, provider);
        });
    }
    chrome::install_glass_provider(&display);
}

fn run_self_check() -> Result<(), String> {
    let mut seen_ids = HashSet::new();
    for panel in PANELS {
        if panel.id.is_empty() || panel.title.is_empty() || panel.icon.is_empty() {
            return Err(format!("panel entry has empty field: {:?}", panel.id));
        }
        if !seen_ids.insert(panel.id) {
            return Err(format!("duplicate panel id: {}", panel.id));
        }
    }
    for &id in SIDEBAR_ORDER {
        if !seen_ids.contains(id) {
            return Err(format!("SIDEBAR_ORDER entry missing from PANELS: {id}"));
        }
    }
    if schema::find_panel(INITIAL_PANEL).is_none() {
        return Err(format!("INITIAL_PANEL missing: {INITIAL_PANEL}"));
    }
    if accent::ACCENT_CHOICES.len() != 9 {
        return Err(format!(
            "expected 9 accent choices, got {}",
            accent::ACCENT_CHOICES.len()
        ));
    }
    let themes = manual_themes::neovim_themes();
    if themes.len() != 100 {
        return Err(format!(
            "expected 100 neovim color themes, got {}",
            themes.len()
        ));
    }
    for t in themes {
        for pal in [&t.light, &t.dark] {
            for role in [
                "primary",
                "on_primary",
                "secondary",
                "tertiary",
                "surface",
                "surface_container",
                "on_surface",
                "on_surface_variant",
                "outline",
                "error",
            ] {
                let hex = pal.get(role);
                if hex.len() != 7
                    || !hex.starts_with('#')
                    || !hex[1..].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(format!("invalid hex in theme {} ({role}): {hex}", t.id));
                }
            }
        }
    }
    if gtk::init().is_ok() {
        app_common::validate_css(style::STYLE_CSS)
            .map_err(|errs| format!("style.css parse error: {}", errs.join("; ")))?;
        app_common::validate_css(&chrome::build_glass_css(0.6))
            .map_err(|errs| format!("glass css parse error: {}", errs.join("; ")))?;
        app_common::validate_css(&accent::build_css())
            .map_err(|errs| format!("accent css parse error: {}", errs.join("; ")))?;
        appearance::self_check_wallpaper_loader()
            .map_err(|err| format!("wallpaper loader check failed: {err}"))?;
        if std::env::var("RINGO_EXPECT_LIQUID_GLASS").as_deref() == Ok("1") {
            appearance::self_check_liquid_glass()
                .map_err(|err| format!("liquid glass check failed: {err}"))?;
        }
        sp_mode::self_check_detail_pages()
            .map_err(|err| format!("sp_mode detail page check failed: {err}"))?;
    }
    Ok(())
}

fn parse_panel_list(raw: &str) -> Result<Vec<&'static str>, String> {
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let panel = schema::find_panel(trimmed)
            .ok_or_else(|| format!("unknown panel id: {trimmed}"))?;
        ids.push(panel.id);
    }
    if ids.is_empty() {
        return Err("empty panel list".to_string());
    }
    Ok(ids)
}

fn main() -> glib::ExitCode {
    if std::env::args().any(|a| a == "--self-check") {
        match run_self_check() {
            Ok(()) => {
                println!("system-settings self-check: ok");
                return glib::ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("system-settings self-check failed: {err}");
                return glib::ExitCode::FAILURE;
            }
        }
    }

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    app.add_main_option(
        "panel",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "Open a settings category",
        Some("ID"),
    );
    app.add_main_option(
        "smoke-test",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Build UI and exit immediately without showing persistent window",
        None,
    );

    let requested_panels: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let smoke_test: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let window_state: Rc<RefCell<Option<Rc<WindowState>>>> = Rc::new(RefCell::new(None));

    app.connect_command_line(clone!(
        #[strong]
        requested_panels,
        #[strong]
        smoke_test,
        move |app, cli| {
            let options = cli.options_dict();
            if options.contains("smoke-test") {
                smoke_test.set(true);
            }
            if let Some(val) = options.lookup_value("panel", Some(glib::VariantTy::STRING)) {
                if let Some(panel_str) = val.str() {
                    let Ok(parsed) = parse_panel_list(panel_str) else {
                        return 2;
                    };
                    *requested_panels.borrow_mut() = parsed;
                }
            }
            app.activate();
            0
        }
    ));

    app.connect_activate(clone!(
        #[strong]
        requested_panels,
        #[strong]
        smoke_test,
        #[strong]
        window_state,
        move |app| {
            load_css();
            let mut slot = window_state.borrow_mut();
            let state = match slot.as_ref() {
                Some(existing) => Rc::clone(existing),
                None => {
                    let created = create_window(app);
                    if !smoke_test.get() {
                        created.select_first_panel();
                    }
                    *slot = Some(Rc::clone(&created));
                    created
                }
            };
            let panels = std::mem::take(&mut *requested_panels.borrow_mut());
            if !panels.is_empty() {
                state.search.set_text("");
                for panel_id in panels {
                    if let Some(row) = state.row_for_panel(panel_id) {
                        state.list.select_row(Some(&row));
                    }
                }
            } else if smoke_test.get() {
                state.select_first_panel();
            }
            if smoke_test.get() {
                let win = state.window.clone();
                let app_ref = app.clone();
                glib::idle_add_local_once(move || {
                    win.close();
                    app_ref.quit();
                });
                return;
            }
            state.window.present();
        }
    ));

    app.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_panels_and_sidebar_order_match() {
        let panel_ids: HashSet<&str> = PANELS.iter().map(|p| p.id).collect();
        assert_eq!(panel_ids.len(), PANELS.len(), "duplicate panel IDs");
        assert_eq!(SIDEBAR_ORDER.len(), 22);
        for &id in SIDEBAR_ORDER {
            assert!(panel_ids.contains(id), "missing panel: {id}");
        }
        let system_pos = SIDEBAR_ORDER
            .iter()
            .position(|&id| id == "system")
            .expect("system in SIDEBAR_ORDER");
        assert_eq!(SIDEBAR_ORDER[system_pos + 1], "software-update");
        assert_eq!(
            schema::find_panel("update").map(|p| p.id),
            Some("software-update")
        );
        assert!(!panel_ids.contains("color"));
        assert!(!SIDEBAR_ORDER.contains(&"color"));
        let display_pos = SIDEBAR_ORDER
            .iter()
            .position(|&id| id == "display")
            .expect("display in SIDEBAR_ORDER");
        assert_eq!(SIDEBAR_ORDER[display_pos - 1], "desktop");
        assert_eq!(SIDEBAR_ORDER[display_pos + 1], "lock-screen");
        assert!(panel_ids.contains(INITIAL_PANEL));
    }

    #[test]
    fn parse_panel_list_handles_single_comma_aliases_and_unknown() {
        assert_eq!(parse_panel_list("appearance").unwrap(), vec!["appearance"]);
        assert_eq!(
            parse_panel_list("appearance, update, menubar").unwrap(),
            vec!["appearance", "software-update", "control-center"]
        );
        assert!(parse_panel_list("appearance,does-not-exist").is_err());
        assert!(parse_panel_list(" , ").is_err());
    }

    #[test]
    fn menubar_and_notch_aliases_resolve_to_control_center() {
        let cc = schema::find_panel("control-center").expect("control-center panel");
        assert_eq!(cc.id, "control-center");
        assert_eq!(schema::find_panel("menubar").map(|p| p.id), Some("control-center"));
        assert_eq!(schema::find_panel("notch").map(|p| p.id), Some("control-center"));
        let aliases = schema::search_aliases("control-center");
        for term in ["ノッチ", "notch", "ぼかし", "ダッシュボード", "天気", "天気予報", "地域", "weather", "location"] {
            assert!(aliases.contains(term), "missing search alias: {term}");
        }
        for removed in ["シェルフ", "壁紙", "スタジオ"] {
            assert!(!aliases.contains(removed), "unexpected removed alias: {removed}");
        }
    }

    #[test]
    fn power_aliases_include_brightness_and_battery() {
        let aliases = schema::search_aliases("power");
        for term in ["明るさ", "バッテリー", "輝度", "詳細設定"] {
            assert!(aliases.contains(term), "missing power search alias: {term}");
        }
    }

    #[test]
    fn dock_autohide_postpatch_labels_preserved() {
        let desktop = schema::find_panel("desktop").expect("desktop panel");
        let PanelContent::Groups(groups) = desktop.content else {
            panic!("desktop should be groups");
        };
        let dock = groups.iter().find(|g| g.title == "Dock").expect("Dock group");
        let autohide = dock
            .rows
            .iter()
            .find_map(|r| match r {
                RowDef::Bool {
                    key: "dock-autohide",
                    title,
                    subtitle,
                    ..
                } => Some((*title, *subtitle)),
                _ => None,
            })
            .expect("dock-autohide row");
        assert_eq!(autohide.0, "Dock を自動的に表示/非表示");
        assert_eq!(autohide.1, Some("使わない間は隠し、画面下端で表示"));
    }

    #[test]
    fn dock_magnification_scale_row_configured() {
        let desktop = schema::find_panel("desktop").expect("desktop panel");
        let PanelContent::Groups(groups) = desktop.content else {
            panic!("desktop should be groups");
        };
        let dock = groups.iter().find(|g| g.title == "Dock").expect("Dock group");
        let magnify = dock
            .rows
            .iter()
            .find_map(|r| match r {
                RowDef::Range {
                    schema,
                    key: "dock-magnification-scale",
                    lo,
                    hi,
                    step,
                    digits,
                    ..
                } => Some((*schema, *lo, *hi, *step, *digits)),
                _ => None,
            })
            .expect("dock-magnification-scale row");
        assert_eq!(magnify.0, "org.ringo.shell.extensions.desktop");
        assert_eq!(magnify.1, 1.0);
        assert_eq!(magnify.2, 3.0);
        assert_eq!(magnify.3, 0.05);
        assert_eq!(magnify.4, 2);

        let dock_tint = dock
            .rows
            .iter()
            .find_map(|r| match r {
                RowDef::Range {
                    schema,
                    key: "dock-tint-strength",
                    lo,
                    hi,
                    step,
                    digits,
                    ..
                } => Some((*schema, *lo, *hi, *step, *digits)),
                _ => None,
            })
            .expect("dock-tint-strength row");
        assert_eq!(dock_tint.0, "org.ringo.shell.extensions.liquid-glass");
        assert_eq!(dock_tint.1, 0.0);
        assert_eq!(dock_tint.2, 1.0);
        assert_eq!(dock_tint.3, 0.05);
        assert_eq!(dock_tint.4, 2);
    }

    #[test]
    fn tiling_window_mode_row_configured() {
        let desktop = schema::find_panel("desktop").expect("desktop panel");
        let PanelContent::Groups(groups) = desktop.content else {
            panic!("desktop should be groups");
        };
        let win_group = groups.iter().find(|g| g.title == "ウィンドウ").expect("ウィンドウ group");
        let row = win_group
            .rows
            .iter()
            .find_map(|r| match r {
                RowDef::Bool {
                    schema,
                    key: "tiling-window-mode",
                    title,
                    ..
                } => Some((*schema, *title)),
                _ => None,
            })
            .expect("tiling-window-mode row");
        assert_eq!(row.0, "org.ringo.shell.extensions.desktop");
        assert_eq!(row.1, "タイリングウィンドウモード");
    }

    #[test]
    fn search_normalization_handles_nfkc_and_case() {
        assert_eq!(helpers::normalize_search("Ｗｉ－Ｆｉ　ＡＢＣ"), "wi-fi abc");
        assert_eq!(helpers::normalize_search("ﾌﾞﾙｰﾄｩｰｽ"), "ブルートゥース");
        assert_eq!(helpers::normalize_search("Liquid Glass"), "liquid glass");
    }

    #[test]
    fn accent_choice_resolution_matches_rules() {
        assert_eq!(accent::ACCENT_CHOICES.len(), 9);
        assert_eq!(
            accent::resolve_choice(Some("multicolor"), Some("blue")),
            Some("multicolor")
        );
        assert_eq!(
            accent::resolve_choice_with_multicolor(
                Some("multicolor"),
                Some("red"),
                Some("red")
            ),
            Some("multicolor")
        );
        assert_eq!(
            accent::resolve_choice_with_multicolor(
                Some("multicolor"),
                Some("pink"),
                Some("red")
            ),
            Some("pink")
        );
        assert_eq!(
            accent::resolve_choice_with_multicolor(
                Some("multicolor"),
                Some("teal"),
                Some("red")
            ),
            None
        );
        assert_eq!(
            accent::resolve_choice(Some("blue"), Some("blue")),
            Some("blue")
        );
        assert_eq!(
            accent::resolve_choice(Some("blue"), Some("slate")),
            Some("graphite")
        );
        assert_eq!(accent::resolve_choice(Some("blue"), Some("teal")), None);
        assert_eq!(accent::resolve_choice(None, None), None);
    }

    #[test]
    fn appearance_mode_and_catalog_xml_parsing() {
        assert_eq!(appearance::appearance_mode("default", true), "auto");
        assert_eq!(appearance::appearance_mode("prefer-dark", true), "auto");
        assert_eq!(appearance::appearance_mode("prefer-dark", false), "dark");
        assert_eq!(appearance::appearance_mode("prefer-light", false), "light");
        assert_eq!(appearance::appearance_mode("default", false), "light");

        let xml = r#"
        <!-- comment -->
        <wallpapers>
          <wallpaper deleted="false">
            <name>Sample &amp; Test</name>
            <filename>/tmp/light.jxl</filename>
            <filename-dark>/tmp/dark.webp</filename-dark>
          </wallpaper>
          <wallpaper deleted="false">
            <name/>
            <filename-dark>/tmp/dark-first.png</filename-dark>
            <filename>/tmp/light-second.png</filename>
          </wallpaper>
          <wallpaper deleted="true">
            <name>Deleted</name>
            <filename>/tmp/deleted.png</filename>
          </wallpaper>
        </wallpapers>
        "#;
        let parsed = appearance::parse_wallpaper_catalog_xml(xml);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name.as_deref(), Some("Sample & Test"));
        assert_eq!(parsed[0].light, "/tmp/light.jxl");
        assert_eq!(parsed[0].dark, "/tmp/dark.webp");
        assert_eq!(parsed[1].name, None);
        assert_eq!(parsed[1].light, "/tmp/light-second.png");
        assert_eq!(parsed[1].dark, "/tmp/dark-first.png");
    }

    #[test]
    fn displays_helpers_sort_modes_and_placement() {
        let modes = vec![
            (
                "1920x1080@60".to_string(),
                1920,
                1080,
                60.0,
                1.0,
                vec![1.0],
                HashMap::new(),
            ),
            (
                "3840x2160@144".to_string(),
                3840,
                2160,
                143.99,
                1.0,
                vec![1.0, 2.0],
                HashMap::new(),
            ),
            (
                "3840x2160@60".to_string(),
                3840,
                2160,
                60.0,
                1.0,
                vec![1.0, 2.0],
                HashMap::new(),
            ),
        ];
        assert_eq!(displays::resolutions(&modes), vec![(3840, 2160), (1920, 1080)]);
        let rates = displays::rates_for(&modes, 3840, 2160);
        assert_eq!(rates.len(), 2);
        assert!((rates[0] - 143.99).abs() < 0.01);
        assert_eq!(
            displays::find_mode(&modes, 3840, 2160, 144.0).as_deref(),
            Some("3840x2160@144")
        );
        assert_eq!(
            displays::read_placement(0, 0, 1920, 1080, -1920, 100, 1920, 1080),
            ("left", 100)
        );
        assert_eq!(
            displays::compute_placement_positions("left", 100, 1920, 1080, 1920, 1080),
            ((1920, 0), (0, 100))
        );
    }

    #[test]
    fn bluetooth_connect_problem_classification() {
        assert_eq!(
            bluetooth::connect_problem("org.bluez.Error.Failed", "br-connection-key-missing"),
            "key"
        );
        assert_eq!(
            bluetooth::connect_problem("timeout", ""),
            "unreachable"
        );
        assert_eq!(
            bluetooth::connect_problem("org.bluez.Error.InProgress", ""),
            "busy"
        );
        assert_eq!(
            bluetooth::connect_problem("org.bluez.Error.NotReady", "Resource Not Ready"),
            "not-ready"
        );
    }

    #[test]
    fn bluetooth_aliases_include_advanced_terms() {
        let aliases = schema::search_aliases("bluetooth");
        for term in ["詳細設定", "アダプタ", "信頼", "ブロック", "rfkill"] {
            assert!(aliases.contains(term), "missing bluetooth alias: {term}");
        }
    }

    #[test]
    fn bluetooth_timeout_formatting_and_options() {
        assert_eq!(bluetooth::format_timeout_label(0, true), "無制限（既定）");
        assert_eq!(
            bluetooth::format_timeout_label(0, false),
            "無制限（手動で切るまで）"
        );
        assert_eq!(bluetooth::format_timeout_label(180, false), "3 分（既定）");
        assert_eq!(bluetooth::format_timeout_label(180, true), "3 分");
        assert_eq!(bluetooth::format_timeout_label(300, false), "5 分");
        assert_eq!(bluetooth::format_timeout_label(45, false), "45 秒");

        assert_eq!(
            bluetooth::timeout_options_with_current(180),
            vec![0, 60, 180, 300, 600, 1800]
        );
        assert_eq!(
            bluetooth::timeout_options_with_current(45),
            vec![0, 45, 60, 180, 300, 600, 1800]
        );
    }

    #[test]
    fn bluetooth_uuid_description_and_dedup() {
        assert_eq!(
            bluetooth::describe_uuid("0000110B-0000-1000-8000-00805F9B34FB"),
            Some("オーディオ出力 (A2DP Sink)")
        );
        assert_eq!(bluetooth::describe_uuid("1812"), Some("入力機器 (BLE HID)"));
        assert_eq!(bluetooth::describe_uuid("12345678-0000-1000-8000-00805f9b34fb"), None);
        assert_eq!(bluetooth::describe_uuid("deadbeef-1111-2222-3333-444455556666"), None);

        let uuids = vec![
            "0000110e-0000-1000-8000-00805f9b34fb".to_string(),
            "0000110c-0000-1000-8000-00805f9b34fb".to_string(),
            "0000110b-0000-1000-8000-00805f9b34fb".to_string(),
            "0000ffff-0000-1000-8000-00805f9b34fb".to_string(),
        ];
        assert_eq!(
            bluetooth::summarize_uuids(&uuids),
            vec!["メディア操作 (AVRCP)", "オーディオ出力 (A2DP Sink)"]
        );
    }

    #[test]
    fn bluetooth_main_conf_parser() {
        let sample = "\
# Comment
[General]
ControllerMode = dual
FastConnectable = true
Privacy = device
Experimental = false

; Another comment
[Policy]
AutoEnable=true
";
        let cfg = bluetooth::parse_bluetooth_main_conf(sample);
        assert_eq!(cfg.controller_mode.as_deref(), Some("dual"));
        assert_eq!(cfg.fast_connectable, Some(true));
        assert_eq!(cfg.privacy.as_deref(), Some("device"));
        assert_eq!(cfg.experimental, Some(false));
        assert_eq!(cfg.auto_enable, Some(true));
    }

    #[test]
    fn bluetooth_rfkill_sysfs_reader() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "system-settings-bt-rfkill-{}-{nanos}",
            std::process::id()
        ));
        let bt = base.join("rfkill0");
        let wlan = base.join("rfkill1");
        std::fs::create_dir_all(&bt).unwrap();
        std::fs::create_dir_all(&wlan).unwrap();
        std::fs::write(bt.join("type"), "bluetooth\n").unwrap();
        std::fs::write(bt.join("name"), "hci0\n").unwrap();
        std::fs::write(bt.join("soft"), "1\n").unwrap();
        std::fs::write(bt.join("hard"), "0\n").unwrap();

        std::fs::write(wlan.join("type"), "wlan\n").unwrap();
        std::fs::write(wlan.join("name"), "phy0\n").unwrap();
        std::fs::write(wlan.join("soft"), "1\n").unwrap();
        std::fs::write(wlan.join("hard"), "0\n").unwrap();

        let entries = bluetooth::read_bluetooth_rfkill_from(&base);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(
            entries,
            vec![bluetooth::RfkillEntry {
                name: "hci0".to_string(),
                soft_blocked: true,
                hard_blocked: false,
            }]
        );
    }

    #[test]
    fn sound_wpctl_parser_reads_sinks_sources_and_ignores_video() {
        let sample = "\
Audio
 ├─ Devices:
 │      44. Built-in Audio Analog Stereo         [alsa]
 ├─ Sinks:
 │  *   49. Built-in Audio Analog Stereo         [vol: 0.42]
 │      50. HDMI Output                          [vol: 0.80 MUTED]
 └─ Sources:
 │  *   55. USB Microphone                       [vol: 0.65]
Video
 ├─ Sinks:
 │      99. Dummy Video Sink                     [vol: 1.00]
";
        let sinks = sound::parse_nodes(sample, "Sinks");
        assert_eq!(sinks.len(), 2);
        assert!(sinks[0].default);
        assert_eq!(sinks[0].id, 49);
        assert!((sinks[0].volume - 0.42).abs() < 0.001);
        assert!(!sinks[0].muted);
        assert!(sinks[1].muted);

        let sources = sound::parse_nodes(sample, "Sources");
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "USB Microphone");
    }

    #[test]
    fn sound_pw_dump_parses_devices_profiles_and_routes() {
        let sample = r#"[
            {
                "id": 54,
                "type": "PipeWire:Interface:Device",
                "info": {
                    "props": {
                        "media.class": "Audio/Device",
                        "device.name": "alsa_card.pci-0000_06_00.1",
                        "device.description": "HDMI Audio"
                    },
                    "params": {
                        "Profile": [{ "index": 2 }],
                        "EnumProfile": [
                            { "index": 0, "name": "off", "description": "オフ", "available": "yes", "priority": 0 },
                            { "index": 1, "name": "hdmi-unavail", "description": "HDMI 2", "available": "no", "priority": 9000 },
                            { "index": 2, "name": "hdmi-1", "description": "HDMI 1", "available": "yes", "priority": 5900 }
                        ],
                        "Route": [{ "index": 10, "direction": "Output" }],
                        "EnumRoute": [
                            { "index": 10, "direction": "Output", "description": "HDMI / DP", "available": "yes", "profiles": [2], "priority": 5000 },
                            { "index": 11, "direction": "Output", "description": "HDMI / DP 2", "available": "no", "profiles": [1], "priority": 4000 }
                        ]
                    }
                }
            },
            {
                "id": 55,
                "type": "PipeWire:Interface:Device",
                "info": {
                    "props": {
                        "media.class": "Audio/Device",
                        "device.name": "alsa_card.pci-0000_0b_00.1",
                        "device.description": "HDMI Audio"
                    },
                    "params": { "Profile": [], "EnumProfile": [] }
                }
            },
            {
                "id": 61,
                "type": "PipeWire:Interface:Device",
                "info": {
                    "props": {
                        "media.class": "Video/Device",
                        "device.name": "v4l2_device.0"
                    }
                }
            }
        ]"#;
        let devs = sound::parse_audio_devices(sample);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].bus_hint, "PCI 06:00.1");
        assert_eq!(devs[1].bus_hint, "PCI 0b:00.1");
        assert_eq!(devs[0].active_profile_index, Some(2));
        // Available first, unavailable next, off last.
        assert_eq!(devs[0].profiles[0].name, "hdmi-1");
        assert_eq!(devs[0].profiles[1].name, "hdmi-unavail");
        assert_eq!(sound::format_profile_label(&devs[0].profiles[1]), "HDMI 2 (未接続)");
        assert_eq!(devs[0].profiles[2].name, "off");
        assert_eq!(sound::format_profile_label(&devs[0].profiles[2]), "オフ");
        assert_eq!(devs[0].active_routes, vec![("Output".to_string(), 10)]);
        assert_eq!(devs[0].routes.len(), 2);
    }

    #[test]
    fn sound_pw_dump_parses_app_streams_and_filters_internals() {
        let sample = r#"[
            {
                "id": 39,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Input/Audio",
                        "node.link-group": "echo-cancel-1",
                        "node.virtual": true,
                        "node.name": "echo_cancel_capture"
                    },
                    "params": { "Props": [{ "volume": 1.0, "mute": false, "channelVolumes": [1.0, 1.0] }] }
                }
            },
            {
                "id": 80,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Audio",
                        "application.name": "Monitor",
                        "stream.monitor": true
                    }
                }
            },
            {
                "id": 81,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Audio",
                        "application.id": "org.nixos.SystemSettings.AlertPreview",
                        "application.name": "pw-play"
                    }
                }
            },
            {
                "id": 82,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Input/Audio",
                        "node.virtual": true,
                        "node.name": "internal_virt"
                    }
                }
            },
            {
                "id": 90,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Output/Audio",
                        "application.name": "Music Player",
                        "media.name": "Playback",
                        "application.icon-name": "multimedia-player"
                    },
                    "params": {
                        "Props": [
                            { "volume": 1.0, "mute": true, "channelVolumes": [0.042875, 0.042875] }
                        ]
                    }
                }
            },
            {
                "id": 91,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "props": {
                        "media.class": "Stream/Input/Audio",
                        "application.name": "Discord",
                        "media.name": "Discord"
                    },
                    "params": {
                        "Props": [
                            { "volume": 1.0, "mute": false, "channelVolumes": [0.512, 0.512] }
                        ]
                    }
                }
            }
        ]"#;
        let streams = sound::parse_app_streams(sample);
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].kind, sound::StreamKind::Playback);
        assert_eq!(streams[0].app_name, "Music Player");
        assert_eq!(streams[0].media_name, "Playback");
        assert_eq!(streams[0].icon_name.as_deref(), Some("multimedia-player"));
        assert!((streams[0].volume - 0.35).abs() < 0.005);
        assert!(streams[0].muted);

        assert_eq!(streams[1].kind, sound::StreamKind::Capture);
        assert_eq!(streams[1].app_name, "Discord");
        assert_eq!(streams[1].media_name, "");
        assert!((streams[1].volume - 0.80).abs() < 0.005);
        assert!(!streams[1].muted);
    }

    #[test]
    fn sound_custom_alert_theme_roundtrip() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "system-settings-sound-test-{}-{nanos}",
            std::process::id()
        ));
        let custom_dir = base.join("__custom");
        std::fs::create_dir_all(&base).unwrap();
        let sample_ogg = base.join("click.ogg");
        std::fs::write(&sample_ogg, b"OggS").unwrap();

        sound::write_custom_alert(&custom_dir, "ringo", Some(&sample_ogg)).unwrap();
        let (inherits, target) = sound::read_custom_alert_state(&custom_dir);
        assert_eq!(inherits.as_deref(), Some("ringo"));
        assert_eq!(target.as_deref(), Some(sample_ogg.as_path()));
        for stem in ["bell-terminal.ogg", "bell-window-system.ogg", "bell.ogg"] {
            assert!(custom_dir.join(stem).symlink_metadata().is_ok());
        }

        sound::write_custom_alert(&custom_dir, "ringo", None).unwrap();
        let (inherits2, target2) = sound::read_custom_alert_state(&custom_dir);
        assert_eq!(inherits2, None);
        assert_eq!(target2, None);
        for stem in ["bell-terminal.ogg", "bell-window-system.ogg", "bell.ogg"] {
            assert!(custom_dir.join(stem).symlink_metadata().is_err());
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn printers_lpstat_parser_extracts_status_uri_and_default() {
        let p = "printer Brother_HL is idle.  enabled since Mon\nprinter PDF is disabled.\n";
        let v = "device for Brother_HL: ipp://printer.local/ipp\n";
        let d = "system default destination: Brother_HL\n";
        let items = printers::parse_printers(p, v, d);
        assert_eq!(items.len(), 2);
        assert!(items[0].default);
        assert_eq!(items[0].state, "idle");
        assert_eq!(items[0].uri, "ipp://printer.local/ipp");
        assert!(!items[1].default);
        assert_eq!(items[1].state, "disabled");
    }

    #[test]
    fn printers_parse_devices_map_filters_generic_schemes() {
        let mut map = HashMap::new();
        map.insert("device-uri:0".to_string(), "ipp".to_string());
        map.insert("device-class:0".to_string(), "network".to_string());
        map.insert("device-info:0".to_string(), "IPP".to_string());
        map.insert(
            "device-uri:1".to_string(),
            "usb://Brother/HL-L2350DW?serial=12345".to_string(),
        );
        map.insert("device-class:1".to_string(), "direct".to_string());
        map.insert("device-info:1".to_string(), "Brother HL-L2350DW".to_string());
        map.insert(
            "device-make-and-model:1".to_string(),
            "Brother HL-L2350DW".to_string(),
        );
        map.insert(
            "device-id:1".to_string(),
            "MFG:Brother;MDL:HL-L2350DW;".to_string(),
        );
        map.insert(
            "device-uri:2".to_string(),
            "ipp://192.168.0.20/ipp/print".to_string(),
        );
        map.insert("device-class:2".to_string(), "network".to_string());

        let devs = printers::parse_devices_map(&map);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].uri, "usb://Brother/HL-L2350DW?serial=12345");
        assert_eq!(devs[0].class, "direct");
        assert_eq!(devs[0].make_and_model, "Brother HL-L2350DW");
        assert_eq!(devs[1].uri, "ipp://192.168.0.20/ipp/print");
        assert_eq!(devs[1].location, "");
    }

    #[test]
    fn printers_parse_lpinfo_devices_extracts_real_uris() {
        let sample = "\
Device: uri = ipp
        class = network
        info = IPP
        make-and-model = Unknown
        device-id =
        location =
Device: uri = usb://EPSON/EP-880AW?serial=ABC
        class = direct
        info = EPSON EP-880AW
        make-and-model = EPSON EP-880AW
        device-id = MFG:EPSON;MDL:EP-880AW;
        location = Desk
";
        let devs = printers::parse_lpinfo_devices(sample);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].uri, "usb://EPSON/EP-880AW?serial=ABC");
        assert_eq!(devs[0].location, "Desk");
        assert_eq!(devs[0].device_id, "MFG:EPSON;MDL:EP-880AW;");
    }

    #[test]
    fn printers_parse_avahi_browse_extracts_ipp_and_txt() {
        let sample = "\
+;enp8s0;IPv4;Brother\\032HL-L2350DW;_ipp._tcp;local
=;enp8s0;IPv4;Brother\\032HL-L2350DW;_ipp._tcp;local;BRN1234.local;192.168.0.50;631;\"rp=ipp/print\" \"ty=Brother HL-L2350DW series\" \"note=Office\" \"usb_MFG=Brother\" \"usb_MDL=HL-L2350DW\"
=;enp8s0;IPv6;Brother\\032HL-L2350DW;_ipps._tcp;local;BRN1234.local;fe80::1;631;\"rp=ipp/print\" \"ty=Brother HL-L2350DW\"
";
        let devs = printers::parse_avahi_browse(sample);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].uri, "ipp://192.168.0.50/ipp/print");
        assert_eq!(devs[0].info, "Brother HL-L2350DW");
        assert_eq!(devs[0].make_and_model, "Brother HL-L2350DW series");
        assert_eq!(devs[0].location, "Office");
        assert_eq!(devs[0].device_id, "MFG:Brother;MDL:HL-L2350DW");
        assert_eq!(devs[1].uri, "ipps://BRN1234.local/ipp/print");
    }

    #[test]
    fn printers_parse_lpinfo_models_puts_everywhere_first() {
        let sample = "\
drv:///sample.drv/generic.ppd Generic PostScript Printer
brlaser:0/cups/model/brlaser/brl2350d.ppd Brother HL-L2350DW series, using brlaser v6
everywhere IPP Everywhere
drv:///cupsfilters.drv/pwgrast.ppd Generic IPP Everywhere Printer
";
        let models = printers::parse_lpinfo_models(sample);
        assert_eq!(models.len(), 4);
        assert_eq!(models[0].ppd_name, "everywhere");
        assert_eq!(
            models[0].description,
            "自動設定（IPP Everywhere / ドライバーレス）"
        );
        assert_eq!(models[1].ppd_name, "brlaser:0/cups/model/brlaser/brl2350d.ppd");
    }

    #[test]
    fn printers_recommend_driver_prefers_everywhere_for_ipp_and_matches_usb() {
        let models = printers::parse_lpinfo_models(
            "\
everywhere IPP Everywhere
brlaser:0/cups/model/brlaser/brl2350d.ppd Brother HL-L2350DW series, using brlaser v6
epson-inkjet-printer-escpr:0/cups/model/epson-inkjet-printer-escpr/Epson-EP-880A.ppd Epson EP-880A Series
drv:///cupsfilters.drv/pwgrast.ppd Generic IPP Everywhere Printer
",
        );

        let ipp_dev = printers::DiscoveredDevice {
            uri: "ipp://192.168.0.50/ipp/print".to_string(),
            class: "network".to_string(),
            info: "Brother HL-L2350DW".to_string(),
            make_and_model: "Brother HL-L2350DW".to_string(),
            device_id: "MFG:Brother;MDL:HL-L2350DW;".to_string(),
            location: String::new(),
        };
        assert_eq!(
            printers::recommend_driver(&ipp_dev, &models).as_deref(),
            Some("everywhere")
        );

        let usb_dev = printers::DiscoveredDevice {
            uri: "usb://Brother/HL-L2350DW?serial=123".to_string(),
            class: "direct".to_string(),
            info: "Brother HL-L2350DW".to_string(),
            make_and_model: "Brother HL-L2350DW".to_string(),
            device_id: "MFG:Brother;MDL:HL-L2350DW;".to_string(),
            location: String::new(),
        };
        assert_eq!(
            printers::recommend_driver(&usb_dev, &models).as_deref(),
            Some("brlaser:0/cups/model/brlaser/brl2350d.ppd")
        );

        let unknown_usb = printers::DiscoveredDevice {
            uri: "usb://Unknown/ModelX".to_string(),
            class: "direct".to_string(),
            info: "Unknown".to_string(),
            make_and_model: "Unknown".to_string(),
            device_id: String::new(),
            location: String::new(),
        };
        assert_eq!(
            printers::recommend_driver(&unknown_usb, &models).as_deref(),
            Some("drv:///cupsfilters.drv/pwgrast.ppd")
        );
    }

    #[test]
    fn printers_parse_ppd_options_and_japanese_labels() {
        let sample = "\
PageSize/Media Size: Letter Legal *A4 B5 Hagaki
Duplex/2-Sided Printing: *None DuplexNoTumble DuplexTumble
ColorModel/Color Mode: Gray *RGB
InputSlot/Media Source: *Auto Tray1
";
        let opts = printers::parse_ppd_options(sample);
        assert_eq!(opts.len(), 4);
        assert_eq!(opts[0].key, "PageSize");
        assert_eq!(opts[0].default, "A4");
        assert_eq!(opts[0].choices, vec!["Letter", "Legal", "A4", "B5", "Hagaki"]);
        assert_eq!(opts[1].default, "None");
        assert_eq!(opts[2].default, "RGB");
        assert!(printers::is_primary_option(&opts[0].key));
        assert_eq!(printers::option_title_ja("PageSize", "Media Size"), "用紙サイズ");
        assert_eq!(
            printers::option_value_ja("Duplex", "DuplexNoTumble"),
            "両面（長辺とじ）"
        );
        assert_eq!(
            printers::option_value_ja("ColorModel", "Gray"),
            "グレースケール（白黒）"
        );
    }

    #[test]
    fn printers_sanitize_validate_and_normalize_uri() {
        assert_eq!(
            printers::sanitize_printer_name("  Brother HL-L2350DW / Office  "),
            "Brother_HL-L2350DW_Office"
        );
        assert_eq!(printers::sanitize_printer_name("日本語だけ"), "Printer");
        assert!(printers::validate_printer_name("Brother_HL-L2350DW").is_ok());
        assert!(printers::validate_printer_name("").is_err());
        assert!(printers::validate_printer_name("bad name").is_err());
        assert!(printers::validate_printer_name("bad/name").is_err());
        assert!(printers::validate_printer_name("bad#name").is_err());

        assert_eq!(
            printers::normalize_manual_uri("192.168.0.50", "ipp"),
            "ipp://192.168.0.50/ipp/print"
        );
        assert_eq!(
            printers::normalize_manual_uri("printer.local", "ipps"),
            "ipps://printer.local/ipp/print"
        );
        assert_eq!(
            printers::normalize_manual_uri("192.168.0.50", "socket"),
            "socket://192.168.0.50:9100"
        );
        assert_eq!(
            printers::normalize_manual_uri("192.168.0.50", "lpd"),
            "lpd://192.168.0.50/queue"
        );
        assert_eq!(
            printers::normalize_manual_uri("ipp://custom/path", "socket"),
            "ipp://custom/path"
        );
    }

    #[test]
    fn goa_feature_summary_joins_supported_labels() {
        assert_eq!(goa::feature_summary(0), "");
        assert_eq!(
            goa::feature_summary(goa::FEATURE_BRANDED | goa::FEATURE_MAIL | goa::FEATURE_CALENDAR),
            "メール・カレンダー"
        );
        assert_eq!(
            goa::feature_summary(
                goa::FEATURE_CONTACTS | goa::FEATURE_FILES | goa::FEATURE_TICKETING
            ),
            "連絡先・ファイル・認証チケット"
        );
    }

    #[test]
    fn goa_partition_branded_preserves_relative_order() {
        let items = vec![
            ("google", true),
            ("imap_smtp", false),
            ("ms_graph", true),
            ("webdav", false),
        ];
        let (branded, other) = goa::partition_branded(items, |item| item.1);
        assert_eq!(
            branded.into_iter().map(|i| i.0).collect::<Vec<_>>(),
            vec!["google", "ms_graph"]
        );
        assert_eq!(
            other.into_iter().map(|i| i.0).collect::<Vec<_>>(),
            vec!["imap_smtp", "webdav"]
        );
    }

    #[test]
    fn accounts_remove_confirmation_body_handles_identity() {
        assert_eq!(
            accounts::remove_confirmation_body("user@example.com"),
            "user@example.com の接続情報をこの PC から削除します。サービス側のデータ自体は消えません。"
        );
        assert_eq!(
            accounts::remove_confirmation_body(""),
            "このアカウントの接続情報をこの PC から削除します。サービス側のデータ自体は消えません。"
        );
    }

    #[test]
    fn privacy_panel_excludes_diagnostics_group() {
        let panel = schema::find_panel("privacy").expect("privacy panel must exist");
        match panel.content {
            PanelContent::Groups(groups) => {
                let titles: Vec<&str> = groups.iter().map(|g| g.title).collect();
                assert_eq!(titles, vec!["デバイス", "履歴"]);
                assert!(!titles.contains(&"診断"));
                for group in groups {
                    for row in group.rows {
                        let key = match row {
                            RowDef::Bool { key, .. }
                            | RowDef::Enum { key, .. }
                            | RowDef::Range { key, .. }
                            | RowDef::Int { key, .. } => *key,
                        };
                        assert_ne!(key, "report-technical-problems");
                    }
                }
            }
            PanelContent::Custom(_) => panic!("privacy panel must use Groups"),
        }
    }

    fn build_ipp_printer_group(name: &str, state: i32, uri: &str) -> Vec<u8> {
        let mut g = vec![0x04u8];
        let push_str = |buf: &mut Vec<u8>, tag: u8, k: &str, v: &str| {
            buf.push(tag);
            buf.extend_from_slice(&(k.len() as u16).to_be_bytes());
            buf.extend_from_slice(k.as_bytes());
            buf.extend_from_slice(&(v.len() as u16).to_be_bytes());
            buf.extend_from_slice(v.as_bytes());
        };
        push_str(&mut g, 0x42, "printer-name", name);
        g.push(0x23);
        g.extend_from_slice(&(13u16).to_be_bytes());
        g.extend_from_slice(b"printer-state");
        g.extend_from_slice(&4u16.to_be_bytes());
        g.extend_from_slice(&state.to_be_bytes());
        push_str(&mut g, 0x45, "device-uri", uri);
        g
    }

    #[test]
    fn printers_ipp_parser_handles_empty_and_multiple_printers() {
        // 0x0406 client-error-not-found -> empty list / None default
        let empty_ipp = [0x02, 0x00, 0x04, 0x06, 0x00, 0x00, 0x00, 0x01, 0x03];
        assert_eq!(printers::parse_ipp_printers(&empty_ipp, ""), Some(Vec::new()));
        assert_eq!(printers::parse_ipp_default_printer(&empty_ipp), Some(None));

        // Multiple printer-attributes-tag groups + default matching
        let mut resp = vec![0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01];
        resp.extend_from_slice(&build_ipp_printer_group(
            "Brother_HL",
            3,
            "ipp://printer.local/ipp/print",
        ));
        resp.extend_from_slice(&build_ipp_printer_group("Epson_EP", 4, "usb://EPSON/EP-880AW"));
        resp.extend_from_slice(&build_ipp_printer_group("Paused_Printer", 5, "lpd://10.0.0.2/q"));
        resp.push(0x03);

        let parsed = printers::parse_ipp_printers(&resp, "Epson_EP").unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "Brother_HL");
        assert_eq!(parsed[0].state, "idle");
        assert_eq!(parsed[0].uri, "ipp://printer.local/ipp/print");
        assert!(!parsed[0].default);

        assert_eq!(parsed[1].name, "Epson_EP");
        assert_eq!(parsed[1].state, "printing");
        assert!(parsed[1].default);

        assert_eq!(parsed[2].name, "Paused_Printer");
        assert_eq!(parsed[2].state, "stopped");
        assert!(!parsed[2].default);

        let mut def_resp = vec![0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x04];
        def_resp.push(0x42);
        def_resp.extend_from_slice(&(12u16).to_be_bytes());
        def_resp.extend_from_slice(b"printer-name");
        def_resp.extend_from_slice(&(8u16).to_be_bytes());
        def_resp.extend_from_slice(b"Epson_EP");
        def_resp.push(0x03);
        assert_eq!(
            printers::parse_ipp_default_printer(&def_resp),
            Some(Some("Epson_EP".to_string()))
        );
    }

    #[test]
    fn printers_decode_http_body_handles_plain_and_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nABCD";
        assert_eq!(printers::decode_http_body(plain).as_deref(), Some(b"ABCD".as_slice()));

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nAB\r\n3\r\nCDE\r\n0\r\n\r\n";
        assert_eq!(
            printers::decode_http_body(chunked).as_deref(),
            Some(b"ABCDE".as_slice())
        );

        let err = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(printers::decode_http_body(err), None);
    }

    #[test]
    fn user_facing_strings_contain_no_gnome_or_mutter_wording() {
        let banned = ["GNOME", "gnome-online-accounts", "Mutter", "gsd-", "GoaClient", "NotchNux"];
        for panel in schema::PANELS {
            assert!(!banned.iter().any(|b| panel.title.contains(b)), "panel title {}: {}", panel.id, panel.title);
            if let schema::PanelContent::Groups(groups) = panel.content {
                for g in groups {
                    assert!(!banned.iter().any(|b| g.title.contains(b)), "group title {}", g.title);
                    if let Some(desc) = g.description {
                        assert!(!banned.iter().any(|b| desc.contains(b)), "group desc {}", desc);
                    }
                    for r in g.rows {
                        let (title, sub) = match r {
                            schema::RowDef::Bool { title, subtitle, .. }
                            | schema::RowDef::Enum { title, subtitle, .. }
                            | schema::RowDef::Range { title, subtitle, .. }
                            | schema::RowDef::Int { title, subtitle, .. } => (*title, *subtitle),
                        };
                        assert!(!banned.iter().any(|b| title.contains(b)), "row title {}", title);
                        if let Some(s) = sub {
                            assert!(!banned.iter().any(|b| s.contains(b)), "row subtitle {}", s);
                        }
                    }
                }
            }
        }
        for f in notch_config::FEATURE_DEFS {
            assert!(!banned.iter().any(|b| f.label.contains(b) || f.description.contains(b)), "notch feature {}: {}", f.id, f.description);
        }
    }
}
