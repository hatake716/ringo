//! Interactive Calendar Widget & Notification Center Calendar Card with
//! GNOME Online Accounts + Google Calendar API v3 integration.
//!
//! Supports three desktop widget sizes (`small` 168×168, `medium` 352×168,
//! `large` 352×352) in both Liquid Glass and 16-bit Pixel-Art render modes,
//! plus the Notification Center calendar card (`build_nc_calendar_card`).

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Timelike, Weekday};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use notchnux_core::calendar::{
    format_event_time, CalendarEvent, CalendarStore, CalendarSyncState,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::pixel_widgets::WidgetRenderStyle;
use crate::sysinfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CalLayoutMode {
    Small,
    Medium,
    Large,
    NotificationCenter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SmallStripAction {
    OpenAgenda,
    OpenAccountSettings,
    RetrySync,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SmallStripSummary {
    pub text: String,
    pub color: Option<String>,
    pub action: SmallStripAction,
}

struct CalendarWidgetViewState {
    display_year: Cell<i32>,
    display_month: Cell<u32>,
    selected_date: Cell<NaiveDate>,
    show_agenda: Cell<bool>,
    last_today: Cell<NaiveDate>,
}

impl CalendarWidgetViewState {
    fn new_for_today(today: NaiveDate) -> Rc<Self> {
        Rc::new(Self {
            display_year: Cell::new(today.year()),
            display_month: Cell::new(today.month()),
            selected_date: Cell::new(today),
            show_agenda: Cell::new(false),
            last_today: Cell::new(today),
        })
    }
}

pub(crate) fn open_google_calendar() {
    if !sysinfo::spawn_detached_app("google-calendar", &[]) {
        sysinfo::spawn_detached_app("gtk-launch", &["org.nixos.GoogleCalendar"]);
    }
}

pub(crate) fn open_online_accounts_settings() {
    sysinfo::spawn_detached_app("nixos-system-settings", &["--panel", "online-accounts"]);
}

pub(crate) fn step_year_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let m0 = (month.clamp(1, 12) as i32) - 1;
    let total = year * 12 + m0 + delta;
    let ny = total.div_euclid(12);
    let nm = total.rem_euclid(12) as u32 + 1;
    (ny, nm)
}

pub(crate) fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = step_year_month(year, month, 1);
    match (
        NaiveDate::from_ymd_opt(year, month, 1),
        NaiveDate::from_ymd_opt(ny, nm, 1),
    ) {
        (Some(a), Some(b)) => (b - a).num_days().clamp(28, 31) as u32,
        _ => 30,
    }
}

pub(crate) fn parse_event_color_rgb(hex: Option<&str>, fallback: [u8; 3]) -> (f64, f64, f64) {
    let rgb = hex
        .and_then(|s| ringo_common::color::parse_hex_rgb(s.trim()))
        .unwrap_or(fallback);
    (
        f64::from(rgb[0]) / 255.0,
        f64::from(rgb[1]) / 255.0,
        f64::from(rgb[2]) / 255.0,
    )
}

pub(crate) fn is_event_past(ev: &CalendarEvent, now: DateTime<Local>) -> bool {
    !ev.all_day && ev.end <= now
}

pub(crate) fn is_event_ongoing(ev: &CalendarEvent, now: DateTime<Local>) -> bool {
    !ev.all_day && ev.start <= now && now < ev.end
}

pub(crate) fn format_event_time_label(ev: &CalendarEvent, show_range: bool) -> String {
    if ev.all_day {
        "終日".to_string()
    } else if show_range {
        format!("{}–{}", format_event_time(ev.start), format_event_time(ev.end))
    } else {
        format_event_time(ev.start)
    }
}

pub(crate) fn weekday_ja_short(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "月",
        Weekday::Tue => "火",
        Weekday::Wed => "水",
        Weekday::Thu => "木",
        Weekday::Fri => "金",
        Weekday::Sat => "土",
        Weekday::Sun => "日",
    }
}

pub(crate) fn format_day_heading(date: NaiveDate, today: NaiveDate) -> String {
    let wd = weekday_ja_short(date.weekday());
    if date == today {
        format!("今日 · {}/{} ({wd})", date.month(), date.day())
    } else if date == today + Duration::days(1) {
        format!("明日 · {}/{} ({wd})", date.month(), date.day())
    } else {
        format!("{}月{}日 ({wd})", date.month(), date.day())
    }
}

fn event_display_date(ev: &CalendarEvent, today: NaiveDate) -> NaiveDate {
    ev.start.date_naive().max(today)
}

pub(crate) fn small_strip_summary(
    state: &CalendarSyncState,
    today_events: &[CalendarEvent],
    upcoming_events: &[CalendarEvent],
    now: DateTime<Local>,
) -> SmallStripSummary {
    let today = now.date_naive();
    let active_today: Vec<&CalendarEvent> = today_events
        .iter()
        .filter(|ev| !is_event_past(ev, now))
        .collect();

    if let Some(first) = active_today.first() {
        let extra = active_today.len().saturating_sub(1);
        let time_prefix = if first.all_day {
            "終日".to_string()
        } else {
            format_event_time(first.start)
        };
        let text = if extra > 0 {
            format!("{time_prefix} {} (+{extra})", first.title)
        } else {
            format!("{time_prefix} {}", first.title)
        };
        return SmallStripSummary {
            text,
            color: first.color.clone(),
            action: SmallStripAction::OpenAgenda,
        };
    }

    if let Some(next_ev) = upcoming_events.first() {
        let d = event_display_date(next_ev, today);
        let day_tag = if d == today + Duration::days(1) {
            "明日".to_string()
        } else {
            format!("{}/{}", d.month(), d.day())
        };
        let time_tag = if next_ev.all_day {
            String::new()
        } else {
            format!(" {}", format_event_time(next_ev.start))
        };
        return SmallStripSummary {
            text: format!("{day_tag}{time_tag} {}", next_ev.title),
            color: next_ev.color.clone(),
            action: SmallStripAction::OpenAgenda,
        };
    }

    match state {
        CalendarSyncState::Loading => SmallStripSummary {
            text: "予定を同期中…".to_string(),
            color: None,
            action: SmallStripAction::None,
        },
        CalendarSyncState::NoGoogleAccount => SmallStripSummary {
            text: "Google 連携設定…".to_string(),
            color: None,
            action: SmallStripAction::OpenAccountSettings,
        },
        CalendarSyncState::CalendarDisabled => SmallStripSummary {
            text: "同期オフ · 設定".to_string(),
            color: None,
            action: SmallStripAction::OpenAccountSettings,
        },
        CalendarSyncState::AttentionNeeded => SmallStripSummary {
            text: "要再認証 · 設定".to_string(),
            color: None,
            action: SmallStripAction::OpenAccountSettings,
        },
        CalendarSyncState::GoaUnavailable => SmallStripSummary {
            text: "アカウント設定…".to_string(),
            color: None,
            action: SmallStripAction::OpenAccountSettings,
        },
        CalendarSyncState::Error(_) => SmallStripSummary {
            text: "同期失敗 · 再試行".to_string(),
            color: None,
            action: SmallStripAction::RetrySync,
        },
        CalendarSyncState::Synced { .. } => SmallStripSummary {
            text: "直近の予定なし".to_string(),
            color: None,
            action: SmallStripAction::OpenAgenda,
        },
    }
}

fn sync_status_caption(state: &CalendarSyncState) -> &'static str {
    match state {
        CalendarSyncState::Loading => "Google 同期中…",
        CalendarSyncState::GoaUnavailable => "アカウント無効",
        CalendarSyncState::NoGoogleAccount => "Google 未連携",
        CalendarSyncState::CalendarDisabled => "同期オフ",
        CalendarSyncState::AttentionNeeded => "再認証が必要",
        CalendarSyncState::Synced { .. } => "Google 同期済み",
        CalendarSyncState::Error(_) => "オフライン / エラー",
    }
}

fn build_day_tooltip(date: NaiveDate, events: &[CalendarEvent]) -> Option<String> {
    if events.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(events.len().min(6) + 1);
    lines.push(format!("{}年{}月{}日 ({})", date.year(), date.month(), date.day(), weekday_ja_short(date.weekday())));
    for ev in events.iter().take(5) {
        let time_s = format_event_time_label(ev, true);
        if ev.location.is_empty() {
            lines.push(format!("• {time_s} {}", ev.title));
        } else {
            lines.push(format!("• {time_s} {} ({})", ev.title, ev.location));
        }
    }
    if events.len() > 5 {
        lines.push(format!("ほか {} 件", events.len() - 5));
    }
    Some(lines.join("\n"))
}

fn build_event_tooltip(ev: &CalendarEvent) -> String {
    let mut lines = Vec::with_capacity(4);
    lines.push(ev.title.clone());
    lines.push(format_event_time_label(ev, true));
    if !ev.location.is_empty() {
        lines.push(format!("場所: {}", ev.location));
    }
    if !ev.calendar_name.is_empty() {
        lines.push(format!("カレンダー: {}", ev.calendar_name));
    }
    lines.join("\n")
}

mod cal_gpu_imp {
    use super::*;

    pub struct GpuCalDotWidgetPriv {
        pub(super) colors: RefCell<Vec<Option<String>>>,
        pub(super) on_filled_pill: Cell<bool>,
        pub(super) single_color: RefCell<Option<String>>,
        pub(super) render_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
    }

    impl Default for GpuCalDotWidgetPriv {
        fn default() -> Self {
            Self {
                colors: RefCell::new(Vec::new()),
                on_filled_pill: Cell::new(false),
                single_color: RefCell::new(None),
                render_style: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuCalDotWidgetPriv {
        const NAME: &'static str = "RingoGpuCalDotWidget";
        type Type = super::GpuCalDotWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuCalDotWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_can_target(false);
        }
    }

    impl WidgetImpl for GpuCalDotWidgetPriv {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let is_single = self.single_color.borrow().is_some();
            if is_single {
                (6, 6, -1, -1)
            } else {
                match orientation {
                    gtk::Orientation::Horizontal => (14, 14, -1, -1),
                    gtk::Orientation::Vertical => (3, 3, -1, -1),
                    _ => (0, 0, -1, -1),
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let wi = obj.width();
            let hi = obj.height();
            if wi <= 0 || hi <= 0 {
                return;
            }
            let Some(st) = self.render_style.borrow().as_ref().map(|r| r.get()) else {
                return;
            };
            let wf = wi as f64;
            let hf = hi as f64;

            if let Some(ref hex) = *self.single_color.borrow() {
                let (r, g, b) = parse_event_color_rgb(Some(hex.as_str()), st.accent_rgb);
                let rgba = gdk::RGBA::new(r as f32, g as f32, b as f32, 0.96);
                if st.pixel_art {
                    snapshot.append_color(
                        &rgba,
                        &gtk::graphene::Rect::new(
                            1.0,
                            1.0,
                            (wf - 2.0).max(3.0) as f32,
                            (hf - 2.0).max(3.0) as f32,
                        ),
                    );
                } else {
                    let pb = gtk::gsk::PathBuilder::new();
                    pb.add_circle(
                        &gtk::graphene::Point::new((wf * 0.5) as f32, (hf * 0.5) as f32),
                        2.5,
                    );
                    snapshot.append_fill(&pb.to_path(), gtk::gsk::FillRule::Winding, &rgba);
                }
                return;
            }

            let colors = self.colors.borrow();
            if colors.is_empty() {
                return;
            }
            let on_filled_pill = self.on_filled_pill.get();
            let count = colors.len().min(3);
            let step = 4.0;
            let total_w = (count as f64) * 2.5 + ((count.saturating_sub(1)) as f64) * 1.5;
            let start_x = ((wf - total_w) * 0.5).max(0.0);
            let cy = (hf * 0.5).max(1.0);
            for (idx, hex_opt) in colors.iter().take(3).enumerate() {
                let (r, g, b) = if on_filled_pill {
                    (1.0, 1.0, 1.0)
                } else {
                    parse_event_color_rgb(hex_opt.as_deref(), st.accent_rgb)
                };
                let rgba = gdk::RGBA::new(r as f32, g as f32, b as f32, 0.96);
                let x = start_x + (idx as f64) * step;
                if st.pixel_art {
                    snapshot.append_color(
                        &rgba,
                        &gtk::graphene::Rect::new(
                            x.floor() as f32,
                            (cy - 1.0).floor().max(0.0) as f32,
                            2.0,
                            2.0,
                        ),
                    );
                } else {
                    let pb = gtk::gsk::PathBuilder::new();
                    pb.add_circle(&gtk::graphene::Point::new((x + 1.25) as f32, cy as f32), 1.25);
                    snapshot.append_fill(&pb.to_path(), gtk::gsk::FillRule::Winding, &rgba);
                }
            }
        }
    }

    #[derive(Default)]
    pub struct GpuCalBarWidgetPriv {
        pub(super) color_hex: RefCell<Option<String>>,
        pub(super) render_style: RefCell<Option<Rc<Cell<WidgetRenderStyle>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GpuCalBarWidgetPriv {
        const NAME: &'static str = "RingoGpuCalBarWidget";
        type Type = super::GpuCalBarWidget;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GpuCalBarWidgetPriv {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_can_target(false);
        }
    }

    impl WidgetImpl for GpuCalBarWidgetPriv {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (3, 3, -1, -1),
                gtk::Orientation::Vertical => (14, 14, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let wi = obj.width();
            let hi = obj.height();
            if wi <= 0 || hi <= 0 {
                return;
            }
            let Some(st) = self.render_style.borrow().as_ref().map(|r| r.get()) else {
                return;
            };
            let hex = self.color_hex.borrow();
            let (r, g, b) = parse_event_color_rgb(hex.as_deref(), st.accent_rgb);
            let rgba = gdk::RGBA::new(r as f32, g as f32, b as f32, 0.96);
            let wf = (wi as f32).max(2.0);
            let hf = (hi as f32).max(8.0);
            let bar_r = gtk::graphene::Rect::new(0.0, 1.0, wf, (hf - 2.0).max(2.0));
            if st.pixel_art {
                snapshot.append_color(&rgba, &bar_r);
                let hi = gdk::RGBA::new(1.0, 1.0, 1.0, 0.35);
                snapshot.append_color(
                    &hi,
                    &gtk::graphene::Rect::new(0.0, 1.0, (wf * 0.5).max(1.0), (hf - 2.0).max(2.0)),
                );
            } else {
                let rad = (wf * 0.5).min(1.5);
                let rr = gtk::gsk::RoundedRect::from_rect(bar_r, rad);
                snapshot.push_rounded_clip(&rr);
                snapshot.append_color(&rgba, &bar_r);
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct GpuCalDotWidget(ObjectSubclass<cal_gpu_imp::GpuCalDotWidgetPriv>)
        @extends gtk::Widget;
}

impl GpuCalDotWidget {
    fn new_multi(
        colors: Vec<Option<String>>,
        on_filled_pill: bool,
        render_style: Rc<Cell<WidgetRenderStyle>>,
    ) -> Self {
        let w: Self = glib::Object::new();
        *w.imp().colors.borrow_mut() = colors;
        w.imp().on_filled_pill.set(on_filled_pill);
        *w.imp().render_style.borrow_mut() = Some(render_style);
        w.set_size_request(14, 3);
        w.set_halign(gtk::Align::Center);
        w.set_valign(gtk::Align::End);
        w.set_margin_bottom(1);
        w
    }

    fn new_single(hex: String, render_style: Rc<Cell<WidgetRenderStyle>>) -> Self {
        let w: Self = glib::Object::new();
        *w.imp().single_color.borrow_mut() = Some(hex);
        *w.imp().render_style.borrow_mut() = Some(render_style);
        w.set_size_request(6, 6);
        w.set_valign(gtk::Align::Center);
        w
    }
}

glib::wrapper! {
    pub struct GpuCalBarWidget(ObjectSubclass<cal_gpu_imp::GpuCalBarWidgetPriv>)
        @extends gtk::Widget;
}

impl GpuCalBarWidget {
    fn new(color_hex: Option<String>, render_style: Rc<Cell<WidgetRenderStyle>>) -> Self {
        let w: Self = glib::Object::new();
        *w.imp().color_hex.borrow_mut() = color_hex;
        *w.imp().render_style.borrow_mut() = Some(render_style);
        w.set_size_request(3, 14);
        w.set_vexpand(true);
        w
    }
}

fn build_day_dots_overlay(
    colors: Vec<Option<String>>,
    on_filled_pill: bool,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) -> GpuCalDotWidget {
    GpuCalDotWidget::new_multi(colors, on_filled_pill, render_style)
}

fn build_calendar_grid_with_markers(
    mode: CalLayoutMode,
    year: i32,
    month: u32,
    today: NaiveDate,
    selected_date: NaiveDate,
    markers: &std::collections::HashMap<u32, Vec<Option<String>>>,
    store: Option<&CalendarStore>,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    on_select_date: Option<Rc<dyn Fn(NaiveDate)>>,
) -> gtk::Grid {
    let grid = gtk::Grid::new();
    let spacing = match mode {
        CalLayoutMode::Small => 1,
        CalLayoutMode::Medium | CalLayoutMode::NotificationCenter => 1,
        CalLayoutMode::Large => 2,
    };
    grid.set_row_spacing(spacing);
    grid.set_column_spacing(spacing);
    grid.set_column_homogeneous(true);
    grid.set_vexpand(mode != CalLayoutMode::NotificationCenter);

    for (i, wd) in ["日", "月", "火", "水", "木", "金", "土"].iter().enumerate() {
        let wl = gtk::Label::new(Some(wd));
        wl.add_css_class("ringo-widget-weekday");
        if i == 0 {
            wl.add_css_class("sunday");
        } else if i == 6 {
            wl.add_css_class("saturday");
        }
        grid.attach(&wl, i as i32, 0, 1, 1);
    }

    let first_wd = NaiveDate::from_ymd_opt(year, month, 1)
        .map(|d| d.weekday().num_days_from_sunday() as i32)
        .unwrap_or(0);
    let dim = days_in_month(year, month);

    for day in 1..=dim {
        let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
            continue;
        };
        let slot = first_wd + (day as i32 - 1);
        let col = slot % 7;
        let row_idx = 1 + (slot / 7);

        let is_today = date == today;
        let is_selected = date == selected_date;

        let btn = gtk::Button::new();
        btn.set_has_frame(false);
        if on_select_date.is_some() {
            btn.set_cursor_from_name(Some("pointer"));
        }
        btn.add_css_class("ringo-cal-day-btn");
        if is_today {
            btn.add_css_class("today");
        }
        if is_selected {
            btn.add_css_class("selected");
        }
        if col == 0 {
            btn.add_css_class("sunday");
        } else if col == 6 {
            btn.add_css_class("saturday");
        }

        let day_lbl = gtk::Label::new(Some(&day.to_string()));
        day_lbl.add_css_class("ringo-cal-day-num");
        day_lbl.set_halign(gtk::Align::Center);
        day_lbl.set_valign(gtk::Align::Center);

        if let Some(colors) = markers.get(&day) {
            btn.add_css_class("has-events");
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&day_lbl));
            let dot_area = build_day_dots_overlay(
                colors.clone(),
                is_today || is_selected,
                Rc::clone(&render_style),
            );
            overlay.add_overlay(&dot_area);
            overlay.set_measure_overlay(&dot_area, false);
            btn.set_child(Some(&overlay));

            if let Some(st) = store {
                let day_events = st.collect_events_for_date(date);
                if let Some(tip) = build_day_tooltip(date, &day_events) {
                    btn.set_tooltip_text(Some(&tip));
                }
            }
        } else {
            btn.set_child(Some(&day_lbl));
        }

        if let Some(ref on_sel) = on_select_date {
            let on_sel = Rc::clone(on_sel);
            btn.connect_clicked(move |_| {
                on_sel(date);
            });
        }
        grid.attach(&btn, col, row_idx, 1, 1);
    }

    grid
}

fn build_interactive_calendar_grid(
    mode: CalLayoutMode,
    year: i32,
    month: u32,
    today: NaiveDate,
    selected_date: NaiveDate,
    store: &CalendarStore,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    on_select_date: Rc<dyn Fn(NaiveDate)>,
) -> gtk::Grid {
    let markers = store.event_markers_in_month(year, month);
    build_calendar_grid_with_markers(
        mode,
        year,
        month,
        today,
        selected_date,
        &markers,
        Some(store),
        render_style,
        Some(on_select_date),
    )
}

fn build_event_row(
    ev: &CalendarEvent,
    now: DateTime<Local>,
    show_range: bool,
    show_location: bool,
    render_style: Rc<Cell<WidgetRenderStyle>>,
    interactive: bool,
) -> gtk::Button {
    let row_btn = gtk::Button::new();
    row_btn.set_has_frame(false);
    if interactive {
        row_btn.set_cursor_from_name(Some("pointer"));
        row_btn.set_tooltip_text(Some(&build_event_tooltip(ev)));
    }
    row_btn.add_css_class("ringo-cal-event-row");
    if is_event_ongoing(ev, now) {
        row_btn.add_css_class("ongoing");
    } else if is_event_past(ev, now) {
        row_btn.add_css_class("past");
    }

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    hbox.set_hexpand(true);

    let bar = GpuCalBarWidget::new(ev.color.clone(), Rc::clone(&render_style));

    let body = gtk::Box::new(gtk::Orientation::Vertical, 1);
    body.set_hexpand(true);

    let top_line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let time_lbl = gtk::Label::new(Some(&format_event_time_label(ev, show_range)));
    time_lbl.add_css_class("ringo-cal-event-time");
    time_lbl.set_xalign(0.0);
    time_lbl.set_valign(gtk::Align::Center);

    let title_lbl = gtk::Label::new(Some(&ev.title));
    title_lbl.add_css_class("ringo-cal-event-title");
    title_lbl.set_xalign(0.0);
    title_lbl.set_hexpand(true);
    title_lbl.set_single_line_mode(true);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);

    top_line.append(&time_lbl);
    top_line.append(&title_lbl);
    body.append(&top_line);

    if show_location && !ev.location.is_empty() {
        let loc_lbl = gtk::Label::new(Some(&ev.location));
        loc_lbl.add_css_class("ringo-cal-event-loc");
        loc_lbl.set_xalign(0.0);
        loc_lbl.set_single_line_mode(true);
        loc_lbl.set_ellipsize(pango::EllipsizeMode::End);
        body.append(&loc_lbl);
    }

    hbox.append(&bar);
    hbox.append(&body);
    row_btn.set_child(Some(&hbox));
    if interactive {
        row_btn.connect_clicked(|_| open_google_calendar());
    }
    row_btn
}

fn build_status_action_box(
    message: &str,
    action_label: Option<&str>,
    action: Rc<dyn Fn()>,
) -> gtk::Box {
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 4);
    box_.set_valign(gtk::Align::Center);
    box_.set_vexpand(true);

    let lbl = gtk::Label::new(Some(message));
    lbl.add_css_class("ringo-cal-status-lbl");
    lbl.set_xalign(0.0);
    lbl.set_wrap(true);
    lbl.set_wrap_mode(pango::WrapMode::WordChar);
    box_.append(&lbl);

    if let Some(btn_text) = action_label {
        let btn = gtk::Button::with_label(btn_text);
        btn.add_css_class("ringo-cal-action-btn");
        btn.set_has_frame(false);
        btn.set_halign(gtk::Align::Start);
        btn.set_cursor_from_name(Some("pointer"));
        btn.connect_clicked(move |_| action());
        box_.append(&btn);
    }

    box_
}

fn build_schedule_list(
    mode: CalLayoutMode,
    selected_date: NaiveDate,
    today: NaiveDate,
    now: DateTime<Local>,
    store: &CalendarStore,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::Box {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 3);
    container.set_hexpand(true);

    let sync_state = store.sync_state();
    let show_range = mode == CalLayoutMode::Large;
    let show_location = mode == CalLayoutMode::Large;

    let day_events = store.collect_events_for_date(selected_date);
    let upcoming_events = if selected_date == today {
        store.collect_upcoming_events(14, now)
    } else {
        Vec::new()
    };
    let has_any_events = !day_events.is_empty() || !upcoming_events.is_empty();

    match &sync_state {
        CalendarSyncState::Loading if !has_any_events => {
            container.append(&build_status_action_box(
                "Google カレンダーと同期中…",
                None,
                Rc::new(|| {}),
            ));
            return container;
        }
        CalendarSyncState::NoGoogleAccount => {
            container.append(&build_status_action_box(
                "Google アカウント未連携",
                Some("連携設定…"),
                Rc::new(open_online_accounts_settings),
            ));
            return container;
        }
        CalendarSyncState::CalendarDisabled => {
            container.append(&build_status_action_box(
                "カレンダー同期がオフです",
                Some("設定を開く"),
                Rc::new(open_online_accounts_settings),
            ));
            return container;
        }
        CalendarSyncState::AttentionNeeded => {
            container.append(&build_status_action_box(
                "Google の再認証が必要です",
                Some("再認証…"),
                Rc::new(open_online_accounts_settings),
            ));
            return container;
        }
        CalendarSyncState::GoaUnavailable => {
            container.append(&build_status_action_box(
                "オンラインアカウント無効",
                Some("設定を開く"),
                Rc::new(open_online_accounts_settings),
            ));
            return container;
        }
        CalendarSyncState::Error(_) if !has_any_events => {
            let st_retry = store.clone();
            container.append(&build_status_action_box(
                "予定を取得できませんでした",
                Some("再試行"),
                Rc::new(move || st_retry.force_refresh()),
            ));
            return container;
        }
        CalendarSyncState::Error(_) => {
            let banner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let warn_lbl = gtk::Label::new(Some("オフライン（キャッシュ表示）"));
            warn_lbl.add_css_class("ringo-cal-status-lbl");
            warn_lbl.set_xalign(0.0);
            warn_lbl.set_hexpand(true);
            warn_lbl.set_ellipsize(pango::EllipsizeMode::End);
            let retry_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
            retry_btn.add_css_class("ringo-cal-nav-btn");
            retry_btn.set_has_frame(false);
            retry_btn.set_tooltip_text(Some("再試行"));
            let st_retry = store.clone();
            retry_btn.connect_clicked(move |_| st_retry.force_refresh());
            banner.append(&warn_lbl);
            banner.append(&retry_btn);
            container.append(&banner);
        }
        _ => {}
    }

    if selected_date == today {
        let mut rendered_any = false;
        if !day_events.is_empty() {
            rendered_any = true;
            for ev in &day_events {
                container.append(&build_event_row(
                    ev,
                    now,
                    show_range,
                    show_location,
                    Rc::clone(&render_style),
                    true,
                ));
            }
        }

        let future_events: Vec<&CalendarEvent> = upcoming_events
            .iter()
            .filter(|ev| event_display_date(ev, today) > today)
            .collect();
        if !future_events.is_empty() {
            rendered_any = true;
            let mut cur_day: Option<NaiveDate> = None;
            for ev in future_events {
                let d = event_display_date(ev, today);
                if cur_day != Some(d) {
                    cur_day = Some(d);
                    let hdr = gtk::Label::new(Some(&format_day_heading(d, today)));
                    hdr.add_css_class("ringo-cal-section-hdr");
                    hdr.set_xalign(0.0);
                    container.append(&hdr);
                }
                container.append(&build_event_row(
                    ev,
                    now,
                    show_range,
                    show_location,
                    Rc::clone(&render_style),
                    true,
                ));
            }
        }

        if !rendered_any {
            container.append(&build_status_action_box(
                "直近の予定はありません",
                None,
                Rc::new(|| {}),
            ));
        }
    } else if day_events.is_empty() {
        container.append(&build_status_action_box(
            "この日の予定はありません",
            None,
            Rc::new(|| {}),
        ));
    } else {
        for ev in &day_events {
            container.append(&build_event_row(
                ev,
                now,
                show_range,
                show_location,
                Rc::clone(&render_style),
                true,
            ));
        }
    }

    container
}

fn make_non_propagating_scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_kinetic_scrolling(true);
    scroll.set_overlay_scrolling(true);
    scroll.set_propagate_natural_width(false);
    scroll.set_propagate_natural_height(false);
    scroll.set_min_content_width(0);
    scroll.set_min_content_height(0);
    scroll.set_hexpand(true);
    scroll.set_vexpand(true);
    scroll.set_child(Some(child));
    scroll
}

fn build_month_nav_header(
    mode: CalLayoutMode,
    year: i32,
    month: u32,
    today: NaiveDate,
    selected_date: NaiveDate,
    store: &CalendarStore,
    view: &Rc<CalendarWidgetViewState>,
    rebuild: &Rc<dyn Fn()>,
) -> gtk::Box {
    let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    hdr_row.add_css_class("ringo-cal-header");
    hdr_row.set_halign(if mode == CalLayoutMode::NotificationCenter {
        gtk::Align::Fill
    } else {
        // Keep top-right corner clear of Mac OS 9 WindowShade box (`cw - 17 .. cw - 7`).
        gtk::Align::Start
    });

    let title_btn = gtk::Button::with_label(&format!("{year}年 {month}月"));
    title_btn.add_css_class("ringo-widget-cal-title");
    title_btn.set_has_frame(false);
    title_btn.set_cursor_from_name(Some("pointer"));
    title_btn.set_tooltip_text(Some("Google カレンダーを開く"));
    title_btn.connect_clicked(|_| open_google_calendar());
    hdr_row.append(&title_btn);

    if mode != CalLayoutMode::Small {
        for (sym, delta, tip) in [("‹", -1, "前の月"), ("›", 1, "次の月")] {
            let nav_btn = gtk::Button::with_label(sym);
            nav_btn.add_css_class("ringo-cal-nav-btn");
            nav_btn.set_has_frame(false);
            nav_btn.set_cursor_from_name(Some("pointer"));
            nav_btn.set_tooltip_text(Some(tip));
            let v = Rc::clone(view);
            let st = store.clone();
            let rb = Rc::clone(rebuild);
            nav_btn.connect_clicked(move |_| {
                let (ny, nm) = step_year_month(v.display_year.get(), v.display_month.get(), delta);
                v.display_year.set(ny);
                v.display_month.set(nm);
                if let Some(mid) = NaiveDate::from_ymd_opt(ny, nm, 15) {
                    st.request_range(mid, 45, false);
                }
                rb();
            });
            hdr_row.append(&nav_btn);
        }

        let is_today_view =
            year == today.year() && month == today.month() && selected_date == today;
        if !is_today_view {
            let today_btn = gtk::Button::with_label("今日");
            today_btn.add_css_class("ringo-cal-today-btn");
            today_btn.set_has_frame(false);
            today_btn.set_cursor_from_name(Some("pointer"));
            let v = Rc::clone(view);
            let rb = Rc::clone(rebuild);
            today_btn.connect_clicked(move |_| {
                let t = Local::now().date_naive();
                v.display_year.set(t.year());
                v.display_month.set(t.month());
                v.selected_date.set(t);
                rb();
            });
            hdr_row.append(&today_btn);
        }

        if mode == CalLayoutMode::NotificationCenter {
            let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            hdr_row.append(&spacer);

            let sync_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
            sync_btn.add_css_class("ringo-cal-nav-btn");
            sync_btn.set_has_frame(false);
            sync_btn.set_cursor_from_name(Some("pointer"));
            sync_btn.set_tooltip_text(Some("Google カレンダーを再同期"));
            let st_sync = store.clone();
            sync_btn.connect_clicked(move |_| st_sync.force_refresh());
            hdr_row.append(&sync_btn);
        }
    }

    hdr_row
}

fn build_small_strip_button(
    summary: SmallStripSummary,
    store: &CalendarStore,
    view: &Rc<CalendarWidgetViewState>,
    rebuild: &Rc<dyn Fn()>,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) -> gtk::Button {
    let strip_btn = gtk::Button::new();
    strip_btn.add_css_class("ringo-cal-small-strip");
    strip_btn.set_has_frame(false);
    strip_btn.set_hexpand(true);
    strip_btn.set_size_request(0, -1);
    strip_btn.set_cursor_from_name(Some("pointer"));
    strip_btn.set_tooltip_text(Some(&summary.text));

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    row.set_hexpand(true);

    if let Some(hex) = summary.color.clone() {
        let dot = GpuCalDotWidget::new_single(hex, Rc::clone(&render_style));
        row.append(&dot);
    }

    let lbl = gtk::Label::new(Some(&summary.text));
    lbl.add_css_class("ringo-cal-small-strip-lbl");
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    lbl.set_single_line_mode(true);
    lbl.set_ellipsize(pango::EllipsizeMode::End);
    row.append(&lbl);

    strip_btn.set_child(Some(&row));

    let action = summary.action;
    let st = store.clone();
    let v = Rc::clone(view);
    let rb = Rc::clone(rebuild);
    strip_btn.connect_clicked(move |_| match action {
        SmallStripAction::OpenAgenda => {
            v.selected_date.set(Local::now().date_naive());
            v.show_agenda.set(true);
            rb();
        }
        SmallStripAction::OpenAccountSettings => open_online_accounts_settings(),
        SmallStripAction::RetrySync => st.force_refresh(),
        SmallStripAction::None => {}
    });
    strip_btn
}

fn render_calendar_widget_contents(
    card: &gtk::Box,
    mode: CalLayoutMode,
    store: &CalendarStore,
    view: &Rc<CalendarWidgetViewState>,
    render_style: &Rc<Cell<WidgetRenderStyle>>,
    rebuild: &Rc<dyn Fn()>,
) {
    while let Some(c) = card.first_child() {
        card.remove(&c);
    }

    let now = Local::now();
    let today = now.date_naive();
    let year = view.display_year.get();
    let month = view.display_month.get();
    let selected_date = view.selected_date.get();

    card.append(&build_month_nav_header(
        mode,
        year,
        month,
        today,
        selected_date,
        store,
        view,
        rebuild,
    ));

    let on_select_date: Rc<dyn Fn(NaiveDate)> = {
        let v = Rc::clone(view);
        let st = store.clone();
        let rb = Rc::clone(rebuild);
        Rc::new(move |date| {
            v.selected_date.set(date);
            v.display_year.set(date.year());
            v.display_month.set(date.month());
            if mode == CalLayoutMode::Small {
                v.show_agenda.set(true);
            }
            if let Some(mid) = NaiveDate::from_ymd_opt(date.year(), date.month(), 15) {
                st.request_range(mid, 45, false);
            }
            rb();
        })
    };

    match mode {
        CalLayoutMode::Small => {
            if view.show_agenda.get() {
                let sub_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let back_btn = gtk::Button::with_label("← 月間");
                back_btn.add_css_class("ringo-cal-today-btn");
                back_btn.set_has_frame(false);
                back_btn.set_cursor_from_name(Some("pointer"));
                {
                    let v = Rc::clone(view);
                    let rb = Rc::clone(rebuild);
                    back_btn.connect_clicked(move |_| {
                        v.show_agenda.set(false);
                        rb();
                    });
                }

                let date_lbl = gtk::Label::new(Some(&format_day_heading(selected_date, today)));
                date_lbl.add_css_class("ringo-cal-section-hdr");
                date_lbl.set_xalign(0.0);
                date_lbl.set_hexpand(true);
                date_lbl.set_single_line_mode(true);
                date_lbl.set_ellipsize(pango::EllipsizeMode::End);

                let sync_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
                sync_btn.add_css_class("ringo-cal-nav-btn");
                sync_btn.set_has_frame(false);
                sync_btn.set_tooltip_text(Some("Google カレンダーを再同期"));
                let st_s = store.clone();
                sync_btn.connect_clicked(move |_| st_s.force_refresh());

                sub_bar.append(&back_btn);
                sub_bar.append(&date_lbl);
                sub_bar.append(&sync_btn);
                card.append(&sub_bar);

                let list_box = build_schedule_list(
                    mode,
                    selected_date,
                    today,
                    now,
                    store,
                    Rc::clone(render_style),
                );
                card.append(&make_non_propagating_scroll(&list_box));
            } else {
                card.append(&build_interactive_calendar_grid(
                    mode,
                    year,
                    month,
                    today,
                    selected_date,
                    store,
                    Rc::clone(render_style),
                    on_select_date,
                ));
                let today_evs = store.collect_events_for_date(today);
                let upcoming_evs = store.collect_upcoming_events(14, now);
                let summary =
                    small_strip_summary(&store.sync_state(), &today_evs, &upcoming_evs, now);
                card.append(&build_small_strip_button(
                    summary,
                    store,
                    view,
                    rebuild,
                    Rc::clone(render_style),
                ));
            }
        }
        CalLayoutMode::Medium | CalLayoutMode::NotificationCenter => {
            let body = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            body.set_vexpand(true);
            body.set_hexpand(true);

            let left_grid = build_interactive_calendar_grid(
                mode,
                year,
                month,
                today,
                selected_date,
                store,
                Rc::clone(render_style),
                on_select_date,
            );
            left_grid.set_size_request(
                if mode == CalLayoutMode::NotificationCenter {
                    152
                } else {
                    144
                },
                -1,
            );
            body.append(&left_grid);

            let sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
            sep.add_css_class("ringo-cal-divider");
            sep.set_size_request(1, -1);
            sep.set_vexpand(true);
            body.append(&sep);

            let right_pane = gtk::Box::new(gtk::Orientation::Vertical, 3);
            right_pane.set_hexpand(true);
            right_pane.set_vexpand(true);

            let sub_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let sub_lbl = gtk::Label::new(Some(&format_day_heading(selected_date, today)));
            sub_lbl.add_css_class("ringo-cal-section-hdr");
            sub_lbl.set_xalign(0.0);
            sub_lbl.set_hexpand(true);
            sub_lbl.set_single_line_mode(true);
            sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
            sub_row.append(&sub_lbl);

            if mode == CalLayoutMode::Medium {
                let sync_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
                sync_btn.add_css_class("ringo-cal-nav-btn");
                sync_btn.set_has_frame(false);
                sync_btn.set_cursor_from_name(Some("pointer"));
                sync_btn.set_tooltip_text(Some("Google カレンダーを再同期"));
                let st_s = store.clone();
                sync_btn.connect_clicked(move |_| st_s.force_refresh());
                sub_row.append(&sync_btn);
            }
            right_pane.append(&sub_row);

            let list_box = build_schedule_list(
                mode,
                selected_date,
                today,
                now,
                store,
                Rc::clone(render_style),
            );
            let scroll = make_non_propagating_scroll(&list_box);
            if mode == CalLayoutMode::NotificationCenter {
                scroll.set_min_content_height(116);
                scroll.set_max_content_height(148);
                scroll.set_propagate_natural_height(true);
            }
            right_pane.append(&scroll);
            body.append(&right_pane);
            card.append(&body);
        }
        CalLayoutMode::Large => {
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            top.set_hexpand(true);

            let left_grid = build_interactive_calendar_grid(
                mode,
                year,
                month,
                today,
                selected_date,
                store,
                Rc::clone(render_style),
                on_select_date,
            );
            left_grid.set_size_request(184, -1);
            top.append(&left_grid);

            let hero = gtk::Box::new(gtk::Orientation::Vertical, 3);
            hero.set_hexpand(true);
            hero.set_valign(gtk::Align::Center);

            let day_num_lbl = gtk::Label::new(Some(&selected_date.day().to_string()));
            day_num_lbl.add_css_class("ringo-cal-hero-day");
            day_num_lbl.set_xalign(0.0);

            let meta_lbl = gtk::Label::new(Some(&format!(
                "{}月 · {}曜日",
                selected_date.month(),
                weekday_ja_short(selected_date.weekday())
            )));
            meta_lbl.add_css_class("ringo-cal-hero-meta");
            meta_lbl.set_xalign(0.0);
            meta_lbl.set_single_line_mode(true);
            meta_lbl.set_ellipsize(pango::EllipsizeMode::End);

            let day_count = store.collect_events_for_date(selected_date).len();
            let count_text = if day_count == 0 {
                "予定なし".to_string()
            } else {
                format!("予定 {day_count}件")
            };
            let count_badge = gtk::Label::new(Some(&count_text));
            count_badge.add_css_class("ringo-cal-count-badge");
            count_badge.set_halign(gtk::Align::Start);

            let sync_state = store.sync_state();
            let status_lbl = gtk::Label::new(Some(sync_status_caption(&sync_state)));
            status_lbl.add_css_class("ringo-cal-status-lbl");
            status_lbl.set_xalign(0.0);
            status_lbl.set_single_line_mode(true);
            status_lbl.set_ellipsize(pango::EllipsizeMode::End);

            let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let sync_btn = gtk::Button::with_label("同期");
            sync_btn.add_css_class("ringo-cal-action-btn");
            sync_btn.set_has_frame(false);
            sync_btn.set_cursor_from_name(Some("pointer"));
            let st_s = store.clone();
            sync_btn.connect_clicked(move |_| st_s.force_refresh());
            btn_row.append(&sync_btn);

            let secondary_btn = match sync_state {
                CalendarSyncState::NoGoogleAccount
                | CalendarSyncState::CalendarDisabled
                | CalendarSyncState::AttentionNeeded
                | CalendarSyncState::GoaUnavailable => {
                    let b = gtk::Button::with_label("連携設定");
                    b.connect_clicked(|_| open_online_accounts_settings());
                    b
                }
                _ => {
                    let b = gtk::Button::with_label("開く");
                    b.connect_clicked(|_| open_google_calendar());
                    b
                }
            };
            secondary_btn.add_css_class("ringo-cal-action-btn");
            secondary_btn.set_has_frame(false);
            secondary_btn.set_cursor_from_name(Some("pointer"));
            btn_row.append(&secondary_btn);

            hero.append(&day_num_lbl);
            hero.append(&meta_lbl);
            hero.append(&count_badge);
            hero.append(&status_lbl);
            hero.append(&btn_row);
            top.append(&hero);
            card.append(&top);

            let sep = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            sep.add_css_class("ringo-cal-divider");
            sep.set_size_request(-1, 1);
            sep.set_hexpand(true);
            card.append(&sep);

            let list_hdr = gtk::Label::new(Some(&format_day_heading(selected_date, today)));
            list_hdr.add_css_class("ringo-cal-section-hdr");
            list_hdr.set_xalign(0.0);
            card.append(&list_hdr);

            let list_box = build_schedule_list(
                mode,
                selected_date,
                today,
                now,
                store,
                Rc::clone(render_style),
            );
            card.append(&make_non_propagating_scroll(&list_box));
        }
    }
}

fn wire_live_calendar_card(
    card: &gtk::Box,
    mode: CalLayoutMode,
    store: &CalendarStore,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    let view = CalendarWidgetViewState::new_for_today(Local::now().date_naive());
    let rebuild_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));

    let rebuild_fn: Rc<dyn Fn()> = {
        let card_w = card.downgrade();
        let st_c = store.clone();
        let v_c = Rc::clone(&view);
        let rs_c = Rc::clone(&render_style);
        let slot_c = Rc::clone(&rebuild_slot);
        Rc::new(move || {
            let Some(c) = card_w.upgrade() else {
                *slot_c.borrow_mut() = None;
                return;
            };
            let Some(rb) = slot_c.borrow().clone() else {
                return;
            };
            render_calendar_widget_contents(&c, mode, &st_c, &v_c, &rs_c, &rb);
        })
    };
    *rebuild_slot.borrow_mut() = Some(Rc::clone(&rebuild_fn));

    rebuild_fn();

    let sub_id = {
        let rb = Rc::clone(&rebuild_fn);
        store.subscribe(move || rb())
    };
    {
        let st_unsub = store.clone();
        let slot_destroy = Rc::clone(&rebuild_slot);
        card.connect_destroy(move |_| {
            st_unsub.unsubscribe(sub_id);
            *slot_destroy.borrow_mut() = None;
        });
    }

    // Periodic 60s refresh gated on date rollover or occlusion so hidden grids never rebuild unnecessarily.
    let card_weak = card.downgrade();
    let v_timer = Rc::clone(&view);
    let rb_timer = Rc::clone(&rebuild_fn);
    let init_now = Local::now();
    let mut last_date = init_now.date_naive();
    let mut last_minute = init_now.hour() * 60 + init_now.minute();
    glib::timeout_add_seconds_local(60, move || {
        if card_weak.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        if crate::widgets::is_desktop_occluded() || crate::sysinfo::is_screen_locked() {
            return glib::ControlFlow::Continue;
        }
        let now = Local::now();
        let today = now.date_naive();
        let cur_min = now.hour() * 60 + now.minute();
        let date_changed = today != v_timer.last_today.get();
        if date_changed {
            let prev_today = v_timer.last_today.replace(today);
            if v_timer.selected_date.get() == prev_today {
                v_timer.selected_date.set(today);
            }
            if v_timer.display_year.get() == prev_today.year()
                && v_timer.display_month.get() == prev_today.month()
            {
                v_timer.display_year.set(today.year());
                v_timer.display_month.set(today.month());
            }
        }
        if date_changed || today != last_date || cur_min != last_minute {
            last_date = today;
            last_minute = cur_min;
            rb_timer();
        }
        glib::ControlFlow::Continue
    });
}

pub(crate) fn populate_calendar_widget_card(
    card: &gtk::Box,
    size: &str,
    store: &CalendarStore,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-calendar");
    let mode = match size {
        "medium" => {
            card.add_css_class("ringo-widget-cal-medium");
            card.set_spacing(4);
            CalLayoutMode::Medium
        }
        "large" => {
            card.add_css_class("ringo-widget-cal-large");
            card.set_spacing(6);
            CalLayoutMode::Large
        }
        _ => {
            card.add_css_class("ringo-widget-cal-small");
            card.set_spacing(2);
            CalLayoutMode::Small
        }
    };
    wire_live_calendar_card(card, mode, store, render_style);
}

fn sample_calendar_events(now: DateTime<Local>) -> (Vec<CalendarEvent>, Vec<CalendarEvent>) {
    use chrono::TimeZone;
    let today = now.date_naive();
    let tomorrow = today + Duration::days(1);
    let mk = |id: &str, title: &str, d: NaiveDate, sh: u32, eh: u32, color: &str| {
        let start = Local
            .with_ymd_and_hms(d.year(), d.month(), d.day(), sh, 0, 0)
            .single()
            .unwrap_or(now);
        let end = Local
            .with_ymd_and_hms(d.year(), d.month(), d.day(), eh, 0, 0)
            .single()
            .unwrap_or(now + Duration::hours(1));
        CalendarEvent {
            id: id.to_string(),
            title: title.to_string(),
            location: String::new(),
            start,
            end,
            all_day: false,
            color: Some(color.to_string()),
            calendar_name: "仕事".to_string(),
            html_link: None,
        }
    };
    let ev1 = mk("pv-1", "朝の同期", today, 10, 11, "#0a84ff");
    let ev2 = mk("pv-2", "設計レビュー", today, 14, 15, "#30d158");
    let ev3 = mk("pv-3", "週次定例", tomorrow, 11, 12, "#ff9f0a");
    (vec![ev1.clone(), ev2.clone()], vec![ev1, ev2, ev3])
}

/// Populates a static, timer-free `calendar` preview card matching real `small` / `medium` / `large` layouts.
pub(crate) fn populate_calendar_preview_card(
    card: &gtk::Box,
    size: &str,
    store: &CalendarStore,
    render_style: Rc<Cell<WidgetRenderStyle>>,
) {
    card.add_css_class("ringo-widget-calendar");
    let mode = match size {
        "medium" => {
            card.add_css_class("ringo-widget-cal-medium");
            card.set_spacing(4);
            CalLayoutMode::Medium
        }
        "large" => {
            card.add_css_class("ringo-widget-cal-large");
            card.set_spacing(6);
            CalLayoutMode::Large
        }
        _ => {
            card.add_css_class("ringo-widget-cal-small");
            card.set_spacing(2);
            CalLayoutMode::Small
        }
    };

    let now = Local::now();
    let today = now.date_naive();
    let year = today.year();
    let month = today.month();

    let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    hdr_row.add_css_class("ringo-cal-header");
    hdr_row.set_halign(gtk::Align::Start);
    let title_btn = gtk::Button::with_label(&format!("{year}年 {month}月"));
    title_btn.add_css_class("ringo-widget-cal-title");
    title_btn.set_has_frame(false);
    hdr_row.append(&title_btn);
    if mode != CalLayoutMode::Small {
        for sym in ["‹", "›"] {
            let nav_btn = gtk::Button::with_label(sym);
            nav_btn.add_css_class("ringo-cal-nav-btn");
            nav_btn.set_has_frame(false);
            hdr_row.append(&nav_btn);
        }
    }
    card.append(&hdr_row);

    let real_today = store.collect_events_for_date(today);
    let real_upcoming = store.collect_upcoming_events(14, now);
    let has_real = !real_today.is_empty() || !real_upcoming.is_empty();

    let (today_events, upcoming_events, markers) = if has_real {
        (
            real_today,
            real_upcoming,
            store.event_markers_in_month(year, month),
        )
    } else {
        let (t_evs, u_evs) = sample_calendar_events(now);
        let mut mk_map: std::collections::HashMap<u32, Vec<Option<String>>> =
            std::collections::HashMap::new();
        mk_map.insert(
            today.day(),
            vec![Some("#0a84ff".to_string()), Some("#30d158".to_string())],
        );
        let tomorrow = today + Duration::days(1);
        if tomorrow.year() == year && tomorrow.month() == month {
            mk_map.insert(tomorrow.day(), vec![Some("#ff9f0a".to_string())]);
        }
        (t_evs, u_evs, mk_map)
    };

    let build_static_list = |show_range: bool, show_location: bool| -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 3);
        container.set_hexpand(true);
        for ev in &today_events {
            container.append(&build_event_row(
                ev,
                now,
                show_range,
                show_location,
                Rc::clone(&render_style),
                false,
            ));
        }
        let future: Vec<&CalendarEvent> = upcoming_events
            .iter()
            .filter(|ev| event_display_date(ev, today) > today)
            .collect();
        if !future.is_empty() {
            let mut cur_day: Option<NaiveDate> = None;
            for ev in future.into_iter().take(3) {
                let d = event_display_date(ev, today);
                if cur_day != Some(d) {
                    cur_day = Some(d);
                    let hdr = gtk::Label::new(Some(&format_day_heading(d, today)));
                    hdr.add_css_class("ringo-cal-section-hdr");
                    hdr.set_xalign(0.0);
                    container.append(&hdr);
                }
                container.append(&build_event_row(
                    ev,
                    now,
                    show_range,
                    show_location,
                    Rc::clone(&render_style),
                    false,
                ));
            }
        }
        container
    };

    match mode {
        CalLayoutMode::Small => {
            card.append(&build_calendar_grid_with_markers(
                mode,
                year,
                month,
                today,
                today,
                &markers,
                None,
                Rc::clone(&render_style),
                None,
            ));
            let summary = small_strip_summary(
                &CalendarSyncState::Synced { account_count: 1 },
                &today_events,
                &upcoming_events,
                now,
            );
            let strip_btn = gtk::Button::new();
            strip_btn.add_css_class("ringo-cal-small-strip");
            strip_btn.set_has_frame(false);
            strip_btn.set_hexpand(true);
            strip_btn.set_size_request(0, -1);

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            row.set_hexpand(true);
            if let Some(hex) = summary.color.clone() {
                let dot = GpuCalDotWidget::new_single(hex, Rc::clone(&render_style));
                row.append(&dot);
            }
            let lbl = gtk::Label::new(Some(&summary.text));
            lbl.add_css_class("ringo-cal-small-strip-lbl");
            lbl.set_xalign(0.0);
            lbl.set_hexpand(true);
            lbl.set_single_line_mode(true);
            lbl.set_ellipsize(pango::EllipsizeMode::End);
            row.append(&lbl);
            strip_btn.set_child(Some(&row));
            card.append(&strip_btn);
        }
        CalLayoutMode::Medium | CalLayoutMode::NotificationCenter => {
            let body = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            body.set_vexpand(true);
            body.set_hexpand(true);

            let left_grid = build_calendar_grid_with_markers(
                mode,
                year,
                month,
                today,
                today,
                &markers,
                None,
                Rc::clone(&render_style),
                None,
            );
            left_grid.set_size_request(144, -1);
            body.append(&left_grid);

            let sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
            sep.add_css_class("ringo-cal-divider");
            sep.set_size_request(1, -1);
            sep.set_vexpand(true);
            body.append(&sep);

            let right_pane = gtk::Box::new(gtk::Orientation::Vertical, 3);
            right_pane.set_hexpand(true);
            right_pane.set_vexpand(true);

            let sub_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let sub_lbl = gtk::Label::new(Some(&format_day_heading(today, today)));
            sub_lbl.add_css_class("ringo-cal-section-hdr");
            sub_lbl.set_xalign(0.0);
            sub_lbl.set_hexpand(true);
            sub_lbl.set_single_line_mode(true);
            sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
            let sync_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
            sync_btn.add_css_class("ringo-cal-nav-btn");
            sync_btn.set_has_frame(false);
            sub_row.append(&sub_lbl);
            sub_row.append(&sync_btn);
            right_pane.append(&sub_row);

            let list_box = build_static_list(false, false);
            list_box.set_vexpand(true);
            right_pane.append(&list_box);
            body.append(&right_pane);
            card.append(&body);
        }
        CalLayoutMode::Large => {
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            top.set_hexpand(true);

            let left_grid = build_calendar_grid_with_markers(
                mode,
                year,
                month,
                today,
                today,
                &markers,
                None,
                Rc::clone(&render_style),
                None,
            );
            left_grid.set_size_request(184, -1);
            top.append(&left_grid);

            let hero = gtk::Box::new(gtk::Orientation::Vertical, 3);
            hero.set_hexpand(true);
            hero.set_valign(gtk::Align::Center);

            let day_num_lbl = gtk::Label::new(Some(&today.day().to_string()));
            day_num_lbl.add_css_class("ringo-cal-hero-day");
            day_num_lbl.set_xalign(0.0);

            let meta_lbl = gtk::Label::new(Some(&format!(
                "{}月 · {}曜日",
                today.month(),
                weekday_ja_short(today.weekday())
            )));
            meta_lbl.add_css_class("ringo-cal-hero-meta");
            meta_lbl.set_xalign(0.0);
            meta_lbl.set_single_line_mode(true);
            meta_lbl.set_ellipsize(pango::EllipsizeMode::End);

            let day_count = today_events.len();
            let count_text = if day_count == 0 {
                "予定なし".to_string()
            } else {
                format!("予定 {day_count}件")
            };
            let count_badge = gtk::Label::new(Some(&count_text));
            count_badge.add_css_class("ringo-cal-count-badge");
            count_badge.set_halign(gtk::Align::Start);

            let status_lbl = gtk::Label::new(Some("Google 同期済み"));
            status_lbl.add_css_class("ringo-cal-status-lbl");
            status_lbl.set_xalign(0.0);
            status_lbl.set_single_line_mode(true);

            let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            for txt in ["同期", "開く"] {
                let b = gtk::Button::with_label(txt);
                b.add_css_class("ringo-cal-action-btn");
                b.set_has_frame(false);
                btn_row.append(&b);
            }

            hero.append(&day_num_lbl);
            hero.append(&meta_lbl);
            hero.append(&count_badge);
            hero.append(&status_lbl);
            hero.append(&btn_row);
            top.append(&hero);
            card.append(&top);

            let sep = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            sep.add_css_class("ringo-cal-divider");
            sep.set_size_request(-1, 1);
            sep.set_hexpand(true);
            card.append(&sep);

            let list_hdr = gtk::Label::new(Some(&format_day_heading(today, today)));
            list_hdr.add_css_class("ringo-cal-section-hdr");
            list_hdr.set_xalign(0.0);
            card.append(&list_hdr);

            let list_box = build_static_list(true, false);
            list_box.set_vexpand(true);
            card.append(&list_box);
        }
    }
}

pub(crate) fn build_nc_calendar_card(store: &CalendarStore) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
    card.add_css_class("ringo-nc-card");
    card.add_css_class("ringo-nc-calendar-card");
    let nc_style = Rc::new(Cell::new(WidgetRenderStyle::default()));
    wire_live_calendar_card(&card, CalLayoutMode::NotificationCenter, store, nc_style);
    card
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn mk_ev(
        id: &str,
        title: &str,
        start_hm: (i32, u32, u32, u32, u32),
        end_hm: (i32, u32, u32, u32, u32),
        all_day: bool,
        color: Option<&str>,
    ) -> CalendarEvent {
        let s = Local
            .with_ymd_and_hms(start_hm.0, start_hm.1, start_hm.2, start_hm.3, start_hm.4, 0)
            .unwrap();
        let e = Local
            .with_ymd_and_hms(end_hm.0, end_hm.1, end_hm.2, end_hm.3, end_hm.4, 0)
            .unwrap();
        CalendarEvent {
            id: id.into(),
            title: title.into(),
            location: String::new(),
            start: s,
            end: e,
            all_day,
            color: color.map(str::to_string),
            calendar_name: "仕事".into(),
            html_link: None,
        }
    }

    #[test]
    fn step_year_month_and_days_in_month_handle_rollovers() {
        assert_eq!(step_year_month(2026, 12, 1), (2027, 1));
        assert_eq!(step_year_month(2026, 1, -1), (2025, 12));
        assert_eq!(step_year_month(2026, 3, -14), (2025, 1));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);
    }

    #[test]
    fn small_strip_summary_prioritizes_active_today_then_upcoming_then_status() {
        let now = Local.with_ymd_and_hms(2026, 12, 29, 13, 0, 0).unwrap();
        let past = mk_ev(
            "1",
            "朝会",
            (2026, 12, 29, 9, 0),
            (2026, 12, 29, 10, 0),
            false,
            Some("#4285f4"),
        );
        let active1 = mk_ev(
            "2",
            "定例MTG",
            (2026, 12, 29, 14, 0),
            (2026, 12, 29, 15, 0),
            false,
            Some("#0b8043"),
        );
        let active2 = mk_ev(
            "3",
            "レビュー",
            (2026, 12, 29, 16, 0),
            (2026, 12, 29, 17, 0),
            false,
            Some("#d50000"),
        );
        let tomorrow = mk_ev(
            "4",
            "年末年始準備",
            (2026, 12, 30, 10, 0),
            (2026, 12, 30, 11, 0),
            false,
            Some("#4285f4"),
        );

        let sum_active = small_strip_summary(
            &CalendarSyncState::Synced { account_count: 1 },
            &[past.clone(), active1.clone(), active2],
            &[active1, tomorrow.clone()],
            now,
        );
        assert_eq!(sum_active.action, SmallStripAction::OpenAgenda);
        assert_eq!(sum_active.color.as_deref(), Some("#0b8043"));
        assert!(sum_active.text.contains("定例MTG (+1)"));

        let sum_tomorrow = small_strip_summary(
            &CalendarSyncState::Synced { account_count: 1 },
            &[past],
            &[tomorrow],
            now,
        );
        assert!(sum_tomorrow.text.starts_with("明日 "));
        assert!(sum_tomorrow.text.contains("年末年始準備"));

        let sum_no_acct = small_strip_summary(&CalendarSyncState::NoGoogleAccount, &[], &[], now);
        assert_eq!(sum_no_acct.action, SmallStripAction::OpenAccountSettings);

        let sum_err =
            small_strip_summary(&CalendarSyncState::Error("net".into()), &[], &[], now);
        assert_eq!(sum_err.action, SmallStripAction::RetrySync);
    }

    #[test]
    fn parse_event_color_and_day_headings_work() {
        let (r, g, b) = parse_event_color_rgb(Some("#ff0080"), [0, 0, 0]);
        assert!((r - 1.0).abs() < 1e-6);
        assert!(g.abs() < 1e-6);
        assert!((b - 128.0 / 255.0).abs() < 1e-6);

        let (fr, fg, fb) = parse_event_color_rgb(Some("invalid"), [0x10, 0x20, 0x30]);
        assert!((fr - 16.0 / 255.0).abs() < 1e-6);
        assert!((fg - 32.0 / 255.0).abs() < 1e-6);
        assert!((fb - 48.0 / 255.0).abs() < 1e-6);

        let d = NaiveDate::from_ymd_opt(2026, 12, 29).unwrap();
        assert!(format_day_heading(d, d).starts_with("今日 · 12/29"));
        assert!(format_day_heading(d + Duration::days(1), d).starts_with("明日 · 12/30"));
        assert_eq!(
            format_day_heading(d + Duration::days(3), d),
            "1月1日 (金)"
        );
    }
}
