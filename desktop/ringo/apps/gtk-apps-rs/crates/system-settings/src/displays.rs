//! Display resolution, refresh rate, rotation, primary, and multi-monitor layout
//! via `org.gnome.Mutter.DisplayConfig`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::f64::consts::PI;
use std::rc::Rc;

use adw::prelude::*;
use glib::clone;

use crate::helpers;

const BUS_NAME: &str = "org.gnome.Mutter.DisplayConfig";
const BUS_PATH: &str = "/org/gnome/Mutter/DisplayConfig";

pub const PERSISTENT: u32 = 2;

const TRANSFORMS: &[(u32, &str)] = &[
    (0, "標準"),
    (1, "90° 回転"),
    (2, "180° 回転"),
    (3, "270° 回転"),
];

pub type MonitorSpec = (String, String, String, String);
pub type ModeTuple = (
    String,
    i32,
    i32,
    f64,
    f64,
    Vec<f64>,
    HashMap<String, glib::Variant>,
);
pub type RawMonitor = (MonitorSpec, Vec<ModeTuple>, HashMap<String, glib::Variant>);
pub type RawLogical = (
    i32,
    i32,
    f64,
    u32,
    bool,
    Vec<MonitorSpec>,
    HashMap<String, glib::Variant>,
);
pub type DisplayState = (
    u32,
    Vec<RawMonitor>,
    Vec<RawLogical>,
    HashMap<String, glib::Variant>,
);

pub type ApplyLogicalItem = (i32, i32, f64, u32, bool, Vec<(String, String)>);

#[derive(Clone, Debug)]
pub struct PreviewRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub name: String,
    pub primary: bool,
}

fn session_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()
}

pub fn get_state() -> Option<DisplayState> {
    let bus = session_bus()?;
    let res = bus
        .call_sync(
            Some(BUS_NAME),
            BUS_PATH,
            BUS_NAME,
            "GetCurrentState",
            None,
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
        )
        .ok()?;
    res.get::<DisplayState>()
}

fn modes_of<'a>(monitors: &'a [RawMonitor], connector: &str) -> &'a [ModeTuple] {
    monitors
        .iter()
        .find(|(spec, _, _)| spec.0 == connector)
        .map(|(_, modes, _)| modes.as_slice())
        .unwrap_or(&[])
}

fn current_mode(modes: &[ModeTuple]) -> Option<&ModeTuple> {
    modes.iter().find(|mode| {
        mode.6
            .get("is-current")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
    })
}

pub fn resolutions(modes: &[ModeTuple]) -> Vec<(i32, i32)> {
    let mut seen: BTreeSet<(i32, i32)> = BTreeSet::new();
    for m in modes {
        seen.insert((m.1, m.2));
    }
    let mut out: Vec<(i32, i32)> = seen.into_iter().collect();
    out.sort_by(|a, b| (b.0 as i64 * b.1 as i64).cmp(&(a.0 as i64 * a.1 as i64)));
    out
}

pub fn rates_for(modes: &[ModeTuple], width: i32, height: i32) -> Vec<f64> {
    let mut seen: HashMap<i64, f64> = HashMap::new();
    for m in modes {
        if m.1 == width && m.2 == height {
            let key = (m.3 * 100.0).round() as i64;
            seen.entry(key).or_insert(m.3);
        }
    }
    let mut keys: Vec<(i64, f64)> = seen.into_iter().collect();
    keys.sort_by(|a, b| b.0.cmp(&a.0));
    keys.into_iter().map(|(_, v)| v).collect()
}

pub fn find_mode(modes: &[ModeTuple], width: i32, height: i32, rate: f64) -> Option<String> {
    let mut best: Option<&str> = None;
    for m in modes {
        if m.1 == width && m.2 == height {
            if (m.3 - rate).abs() < 0.01 {
                return Some(m.0.clone());
            }
            if best.is_none() {
                best = Some(m.0.as_str());
            }
        }
    }
    best.map(|s| s.to_string())
}

pub fn apply_config(logical: &[ApplyLogicalItem], method: u32) -> Option<String> {
    let state = get_state()?;
    let serial = state.0;
    let payload: Vec<(
        i32,
        i32,
        f64,
        u32,
        bool,
        Vec<(String, String, HashMap<String, glib::Variant>)>,
    )> = logical
        .iter()
        .map(|(x, y, scale, transform, primary, mons)| {
            let infos = mons
                .iter()
                .map(|(conn, mode_id)| (conn.clone(), mode_id.clone(), HashMap::new()))
                .collect();
            (*x, *y, *scale, *transform, *primary, infos)
        })
        .collect();

    let Some(bus) = session_bus() else {
        return Some("コンポジタ (ringo-shell) に接続できない".to_string());
    };
    let params = (
        serial,
        method,
        payload,
        HashMap::<String, glib::Variant>::new(),
    )
        .to_variant();
    if let Err(err) = bus.call_sync(
        Some(BUS_NAME),
        BUS_PATH,
        BUS_NAME,
        "ApplyMonitorsConfig",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
    ) {
        return Some(helpers::dbus_short_error(&err));
    }
    None
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, radius: f64) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = radius.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

fn build_layout_preview() -> (gtk::DrawingArea, Rc<RefCell<Vec<PreviewRect>>>) {
    let rects: Rc<RefCell<Vec<PreviewRect>>> = Rc::new(RefCell::new(Vec::new()));
    let area = gtk::DrawingArea::new();
    area.set_content_height(150);

    let rects_draw = Rc::clone(&rects);
    area.set_draw_func(move |_area, cr, width, height| {
        let rects = rects_draw.borrow();
        if rects.is_empty() {
            return;
        }
        let min_x = rects.iter().map(|r| r.x).min().unwrap_or(0) as f64;
        let min_y = rects.iter().map(|r| r.y).min().unwrap_or(0) as f64;
        let max_x = rects.iter().map(|r| r.x + r.w).max().unwrap_or(1) as f64;
        let max_y = rects.iter().map(|r| r.y + r.h).max().unwrap_or(1) as f64;
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);

        let margin = 12.0;
        let w_f = f64::from(width);
        let h_f = f64::from(height);
        let scale = ((w_f - margin * 2.0) / span_x).min((h_f - margin * 2.0) / span_y);
        let offset_x = (w_f - span_x * scale) / 2.0;
        let offset_y = (h_f - span_y * scale) / 2.0;

        let dark = adw::StyleManager::default().is_dark();

        // Soft macOS arrangement stage background
        rounded_rect(cr, 2.0, 4.0, w_f - 4.0, h_f - 8.0, 10.0);
        if dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.04);
        } else {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.03);
        }
        let _ = cr.fill();

        for r in rects.iter() {
            let rx = offset_x + (f64::from(r.x) - min_x) * scale + 1.5;
            let ry = offset_y + (f64::from(r.y) - min_y) * scale + 1.5;
            let rw = (f64::from(r.w) * scale - 3.0).max(8.0);
            let rh = (f64::from(r.h) * scale - 3.0).max(8.0);

            // Drop shadow
            cr.set_source_rgba(0.0, 0.0, 0.0, if dark { 0.34 } else { 0.14 });
            rounded_rect(cr, rx, ry + 1.5, rw, rh, 7.0);
            let _ = cr.fill();

            // Display surface fill (clipped for top menu bar on primary)
            let _ = cr.save();
            rounded_rect(cr, rx, ry, rw, rh, 7.0);
            cr.clip();

            let grad = cairo::LinearGradient::new(rx, ry, rx, ry + rh);
            if r.primary {
                grad.add_color_stop_rgb(0.0, 0.28, 0.58, 0.96);
                grad.add_color_stop_rgb(1.0, 0.14, 0.41, 0.84);
            } else if dark {
                grad.add_color_stop_rgb(0.0, 0.28, 0.30, 0.36);
                grad.add_color_stop_rgb(1.0, 0.20, 0.22, 0.27);
            } else {
                grad.add_color_stop_rgb(0.0, 0.82, 0.84, 0.89);
                grad.add_color_stop_rgb(1.0, 0.72, 0.75, 0.81);
            }
            let _ = cr.set_source(&grad);
            cr.rectangle(rx, ry, rw, rh);
            let _ = cr.fill();

            if r.primary {
                // macOS white menu bar indicator strip across the primary display top edge
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.90);
                cr.rectangle(rx, ry, rw, 5.5_f64.min(rh * 0.16));
                let _ = cr.fill();
            }
            let _ = cr.restore();

            // Border rim
            rounded_rect(cr, rx + 0.5, ry + 0.5, rw - 1.0, rh - 1.0, 6.5);
            if r.primary {
                cr.set_source_rgba(1.0, 1.0, 1.0, if dark { 0.38 } else { 0.55 });
            } else if dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.18);
            }
            cr.set_line_width(1.25);
            let _ = cr.stroke();

            cr.select_font_face("sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            cr.set_font_size(11.0);
            if let Ok(ext) = cr.text_extents(&r.name) {
                if ext.width() < rw - 10.0 && rh > 24.0 {
                    if r.primary || dark {
                        cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
                    } else {
                        cr.set_source_rgba(0.0, 0.0, 0.0, 0.82);
                    }
                    cr.move_to(
                        rx + (rw - ext.width()) / 2.0 - ext.x_bearing(),
                        ry + rh / 2.0 - ext.height() / 2.0 - ext.y_bearing()
                            + if r.primary { 2.0 } else { 0.0 },
                    );
                    let _ = cr.show_text(&r.name);
                }
            }
        }
    });

    let dark_handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::new(RefCell::new(None));
    area.connect_map(clone!(
        #[strong]
        dark_handler,
        move |a| {
            let weak = a.downgrade();
            let id = adw::StyleManager::default().connect_dark_notify(move |_| {
                if let Some(area) = weak.upgrade() {
                    area.queue_draw();
                }
            });
            *dark_handler.borrow_mut() = Some(id);
        }
    ));
    area.connect_unmap(move |_| {
        if let Some(id) = dark_handler.borrow_mut().take() {
            adw::StyleManager::default().disconnect(id);
        }
    });

    (area, rects)
}

fn label_of(connector: &str, monitors: &[RawMonitor]) -> String {
    for (spec, _, props) in monitors {
        if spec.0 == connector {
            if let Some(name) = props
                .get("display-name")
                .and_then(|v| v.get::<String>())
                .filter(|s| !s.is_empty())
            {
                return name;
            }
            return connector.to_string();
        }
    }
    connector.to_string()
}

fn logical_size(connector: &str, transform: u32, monitors: &[RawMonitor]) -> (i32, i32) {
    let Some(cur) = current_mode(modes_of(monitors, connector)) else {
        return (1920, 1080);
    };
    if transform == 1 || transform == 3 {
        (cur.2, cur.1)
    } else {
        (cur.1, cur.2)
    }
}

pub fn read_placement(
    bx: i32,
    by: i32,
    bw: i32,
    _bh: i32,
    ox: i32,
    oy: i32,
    ow: i32,
    oh: i32,
) -> (&'static str, i32) {
    if ox >= bx + bw {
        ("right", oy - by)
    } else if ox + ow <= bx {
        ("left", oy - by)
    } else if oy + oh <= by {
        ("top", ox - bx)
    } else {
        ("bottom", ox - bx)
    }
}

pub fn compute_placement_positions(
    side: &str,
    shift: i32,
    bw: i32,
    bh: i32,
    ow: i32,
    oh: i32,
) -> ((i32, i32), (i32, i32)) {
    let base_pos = (0, 0);
    let other_pos = match side {
        "right" => (bw, shift),
        "left" => (-ow, shift),
        "top" => (shift, -oh),
        _ => (shift, bh),
    };
    let min_x = base_pos.0.min(other_pos.0);
    let min_y = base_pos.1.min(other_pos.1);
    (
        (base_pos.0 - min_x, base_pos.1 - min_y),
        (other_pos.0 - min_x, other_pos.1 - min_y),
    )
}

struct DisplaysState {
    root: gtk::Box,
    page: RefCell<Option<adw::PreferencesPage>>,
    rebuilding: Cell<bool>,
}

fn night_light_group() -> Option<adw::PreferencesGroup> {
    let settings = helpers::try_settings("org.gnome.settings-daemon.plugins.color")?;
    let group = adw::PreferencesGroup::builder()
        .title("夜間モード")
        .description("夜間モード用の互換設定です（現在の Ringo 構成では gsd-color と位置情報サービスを無効化しているため色温度は変化しません）")
        .build();

    let enabled_row = adw::SwitchRow::builder().title("夜間モード").build();
    settings
        .bind("night-light-enabled", &enabled_row, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&enabled_row);

    let auto_row = adw::SwitchRow::builder()
        .title("日の入りから日の出まで自動")
        .build();
    settings
        .bind("night-light-schedule-automatic", &auto_row, "active")
        .flags(gio::SettingsBindFlags::DEFAULT)
        .build();
    group.add(&auto_row);

    const TEMPS: &[(u32, &str)] = &[
        (2700, "とても暖かい (2700K)"),
        (3200, "暖かい (3200K)"),
        (3700, "標準 (3700K)"),
        (4200, "やや自然 (4200K)"),
        (4700, "自然 (4700K)"),
    ];
    let labels: Vec<&str> = TEMPS.iter().map(|(_, l)| *l).collect();
    let temp_row = adw::ComboRow::builder().title("色温度").build();
    temp_row.set_model(Some(&gtk::StringList::new(&labels)));
    let cur_temp = settings.uint("night-light-temperature");
    let nearest = TEMPS
        .iter()
        .enumerate()
        .min_by_key(|(_, (t, _))| (*t as i64 - cur_temp as i64).abs())
        .map(|(i, _)| i)
        .unwrap_or(2);
    temp_row.set_selected(nearest as u32);
    let settings_t = settings.clone();
    temp_row.connect_selected_notify(move |r| {
        if let Some(&(t, _)) = TEMPS.get(r.selected() as usize) {
            let _ = settings_t.set_uint("night-light-temperature", t);
        }
    });
    group.add(&temp_row);

    Some(group)
}

impl DisplaysState {
    fn rebuild(&self) {
        self.rebuilding.set(true);
        if let Some(old) = self.page.borrow_mut().take() {
            self.root.remove(&old);
        }

        let page = adw::PreferencesPage::new();
        page.set_vexpand(true);

        if let Some((_serial, monitors, logical, _props)) = get_state() {
            let mut placement: HashMap<String, (i32, i32, f64, u32, bool)> = HashMap::new();
            for (x, y, scale, transform, primary, mons, _) in &logical {
                for spec in mons {
                    placement.insert(spec.0.clone(), (*x, *y, *scale, *transform, *primary));
                }
            }
            for (spec, modes, mprops) in &monitors {
                page.add(&self.monitor_group(
                    &spec.0,
                    spec,
                    modes,
                    mprops,
                    placement.get(&spec.0).copied(),
                    &logical,
                    &monitors,
                ));
            }
            if monitors.len() > 1 {
                page.add(&self.layout_group(&logical, &monitors));
            }
        } else {
            page.add(&helpers::status_group(
                "画面の情報を取得できない",
                Some("コンポジタ (ringo-shell) が応答しない"),
            ));
        }

        if let Some(nl) = night_light_group() {
            page.add(&nl);
        }

        self.root.append(&page);
        *self.page.borrow_mut() = Some(page);
        self.rebuilding.set(false);
    }

    fn monitor_group(
        &self,
        connector: &str,
        spec: &MonitorSpec,
        modes: &[ModeTuple],
        mprops: &HashMap<String, glib::Variant>,
        place: Option<(i32, i32, f64, u32, bool)>,
        logical: &[RawLogical],
        monitors: &[RawMonitor],
    ) -> adw::PreferencesGroup {
        let display_name = mprops
            .get("display-name")
            .and_then(|v| v.get::<String>())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| connector.to_string());
        let group = adw::PreferencesGroup::builder()
            .title(&display_name)
            .description(format!("{connector} — {} {}", spec.1, spec.2))
            .build();

        let Some((_x, _y, scale, transform, primary)) = place else {
            group.add(&adw::ActionRow::builder().title("この画面は使われていない").build());
            return group;
        };
        let Some(cur) = current_mode(modes) else {
            group.add(&adw::ActionRow::builder().title("現在のモードが分からない").build());
            return group;
        };
        let (cur_w, cur_h, cur_rate) = (cur.1, cur.2, cur.3);

        let res_list = resolutions(modes);
        let res_labels: Vec<String> = res_list.iter().map(|(w, h)| format!("{w} × {h}")).collect();
        let res_refs: Vec<&str> = res_labels.iter().map(|s| s.as_str()).collect();
        let res_row = adw::ComboRow::builder().title("解像度").build();
        res_row.set_model(Some(&gtk::StringList::new(&res_refs)));
        if let Some(pos) = res_list.iter().position(|&(w, h)| w == cur_w && h == cur_h) {
            res_row.set_selected(pos as u32);
        }
        group.add(&res_row);

        let rate_row = adw::ComboRow::builder().title("リフレッシュレート").build();
        group.add(&rate_row);
        let rates_state: Rc<RefCell<Vec<f64>>> = Rc::new(RefCell::new(Vec::new()));

        let fill_rates = {
            let modes = modes.to_vec();
            let rate_row = rate_row.clone();
            let rates_state = Rc::clone(&rates_state);
            move |width: i32, height: i32, want: f64| {
                let rates = rates_for(&modes, width, height);
                let labels: Vec<String> = rates
                    .iter()
                    .map(|r| {
                        if (r % 1.0).abs() > f64::EPSILON {
                            format!("{r:.2} Hz")
                        } else {
                            format!("{r:.0} Hz")
                        }
                    })
                    .collect();
                let label_refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
                rate_row.set_model(Some(&gtk::StringList::new(&label_refs)));
                let nearest = rates
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| ((*a - want).abs()).total_cmp(&((*b - want).abs())))
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                rate_row.set_selected(nearest as u32);
                *rates_state.borrow_mut() = rates;
            }
        };
        fill_rates(cur_w, cur_h, cur_rate);

        let scale_values: Vec<f64> = if cur.5.is_empty() {
            vec![1.0, 2.0]
        } else {
            cur.5.clone()
        };
        let scale_labels: Vec<String> = scale_values
            .iter()
            .map(|s| format!("{}%", (s * 100.0).round() as i32))
            .collect();
        let scale_refs: Vec<&str> = scale_labels.iter().map(|s| s.as_str()).collect();
        let scale_row = adw::ComboRow::builder().title("拡大縮小").build();
        scale_row.set_model(Some(&gtk::StringList::new(&scale_refs)));
        let cur_scale_idx = scale_values
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| ((*a - scale).abs()).total_cmp(&((*b - scale).abs())))
            .map(|(i, _)| i)
            .unwrap_or(0);
        scale_row.set_selected(cur_scale_idx as u32);
        group.add(&scale_row);

        let rot_labels: Vec<&str> = TRANSFORMS.iter().map(|(_, l)| *l).collect();
        let rot_row = adw::ComboRow::builder().title("向き").build();
        rot_row.set_model(Some(&gtk::StringList::new(&rot_labels)));
        let rot_idx = TRANSFORMS
            .iter()
            .position(|(v, _)| *v == transform)
            .unwrap_or(0);
        rot_row.set_selected(rot_idx as u32);
        group.add(&rot_row);

        let primary_row = adw::SwitchRow::builder().title("メインの画面にする").build();
        primary_row.set_active(primary);
        primary_row.set_sensitive(!primary);
        group.add(&primary_row);

        let suppressing = Rc::new(Cell::new(false));
        let collect_and_apply = {
            let connector = connector.to_string();
            let modes = modes.to_vec();
            let logical = logical.to_vec();
            let monitors = monitors.to_vec();
            let res_list = res_list.clone();
            let res_row = res_row.clone();
            let rate_row = rate_row.clone();
            let scale_row = scale_row.clone();
            let scale_values = scale_values.clone();
            let rot_row = rot_row.clone();
            let primary_row = primary_row.clone();
            let rates_state = Rc::clone(&rates_state);
            let root = self.root.clone();
            let rebuilding_flag = &self.rebuilding;
            let _ = rebuilding_flag;
            let suppressing = Rc::clone(&suppressing);
            move || {
                if suppressing.get() {
                    return;
                }
                let res_i = res_row.selected() as usize;
                let Some(&(width, height)) = res_list.get(res_i) else {
                    return;
                };
                let rates = rates_state.borrow();
                let rate_i = rate_row.selected() as usize;
                let rate = rates.get(rate_i).copied().unwrap_or(cur_rate);
                let Some(mode_id) = find_mode(&modes, width, height, rate) else {
                    return;
                };
                let new_scale = scale_values
                    .get(scale_row.selected() as usize)
                    .copied()
                    .unwrap_or(scale);
                let new_transform = TRANSFORMS
                    .get(rot_row.selected() as usize)
                    .map(|(v, _)| *v)
                    .unwrap_or(0);
                let make_primary = primary_row.is_active();

                let mut payload: Vec<ApplyLogicalItem> = Vec::new();
                for (lx, ly, lscale, ltrans, lprim, lmons, _) in &logical {
                    if lmons.iter().any(|m| m.0 == connector) {
                        payload.push((
                            *lx,
                            *ly,
                            new_scale,
                            new_transform,
                            make_primary || *lprim,
                            vec![(connector.clone(), mode_id.clone())],
                        ));
                    } else {
                        let mut infos = Vec::new();
                        for m in lmons {
                            if let Some(cur_m) = current_mode(modes_of(&monitors, &m.0)) {
                                infos.push((m.0.clone(), cur_m.0.clone()));
                            }
                        }
                        let prim = *lprim && !make_primary;
                        payload.push((*lx, *ly, *lscale, *ltrans, prim, infos));
                    }
                }
                if let Some(err) = apply_config(&payload, PERSISTENT) {
                    helpers::show_error_for(&root, "画面の設定を変えられなかった", &err);
                }
            }
        };

        let fill_on_res = fill_rates.clone();
        let apply_res = collect_and_apply.clone();
        let res_list_cb = res_list;
        let sup_res = Rc::clone(&suppressing);
        res_row.connect_selected_notify(move |r| {
            if let Some(&(w, h)) = res_list_cb.get(r.selected() as usize) {
                sup_res.set(true);
                fill_on_res(w, h, cur_rate);
                sup_res.set(false);
                apply_res();
            }
        });
        let apply_rate = collect_and_apply.clone();
        rate_row.connect_selected_notify(move |_| apply_rate());
        let apply_scale = collect_and_apply.clone();
        scale_row.connect_selected_notify(move |_| apply_scale());
        let apply_rot = collect_and_apply.clone();
        rot_row.connect_selected_notify(move |_| apply_rot());
        primary_row.connect_active_notify(move |_| collect_and_apply());

        group
    }

    fn layout_group(
        &self,
        logical: &[RawLogical],
        monitors: &[RawMonitor],
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("配置")
            .description("2 台目をどこに置くか")
            .build();

        let mut entries: Vec<(String, i32, i32, u32, bool)> = Vec::new();
        for (x, y, _scale, transform, primary, mons, _) in logical {
            for m in mons {
                entries.push((m.0.clone(), *x, *y, *transform, *primary));
            }
        }
        if entries.len() < 2 {
            group.add(&adw::ActionRow::builder().title("配置を変えるには 2 台以上が要る").build());
            return group;
        }

        let base = entries
            .iter()
            .find(|e| e.4)
            .cloned()
            .unwrap_or_else(|| entries[0].clone());
        let other = entries
            .iter()
            .find(|e| e.0 != base.0)
            .cloned()
            .unwrap_or_else(|| entries[1].clone());

        let base_name = label_of(&base.0, monitors);
        let other_name = label_of(&other.0, monitors);
        let (bw, bh) = logical_size(&base.0, base.3, monitors);
        let (ow, oh) = logical_size(&other.0, other.3, monitors);
        let (initial_side, initial_offset) =
            read_placement(base.1, base.2, bw, bh, other.1, other.2, ow, oh);

        let (preview_area, preview_rects) = build_layout_preview();
        let preview_row = adw::PreferencesRow::new();
        preview_row.set_activatable(false);
        preview_row.set_child(Some(&preview_area));
        group.add(&preview_row);

        let sides = [("right", "右"), ("left", "左"), ("top", "上"), ("bottom", "下")];
        let side_labels: Vec<&str> = sides.iter().map(|(_, l)| *l).collect();
        let side_row = adw::ComboRow::builder()
            .title(format!("{other_name} の位置"))
            .subtitle(format!("{base_name} から見て"))
            .build();
        side_row.set_model(Some(&gtk::StringList::new(&side_labels)));
        let side_idx = sides
            .iter()
            .position(|(v, _)| *v == initial_side)
            .unwrap_or(0);
        side_row.set_selected(side_idx as u32);
        group.add(&side_row);

        let offset_row = adw::ActionRow::builder().title("上下のずれ").build();
        let scale_widget = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
        helpers::disable_scale_scroll(&scale_widget);
        scale_widget.set_draw_value(false);
        scale_widget.set_digits(0);
        scale_widget.set_hexpand(false);
        scale_widget.set_size_request(132, -1);
        scale_widget.set_valign(gtk::Align::Center);
        scale_widget.add_css_class("settings-range-scale");

        let offset_entry = gtk::SpinButton::with_range(0.0, 1.0, 1.0);
        offset_entry.set_digits(0);
        offset_entry.set_numeric(true);
        offset_entry.set_width_chars(4);
        offset_entry.set_max_width_chars(5);
        offset_entry.set_valign(gtk::Align::Center);
        offset_entry.add_css_class("settings-range-spin");

        let offset_controls = app_common::make_box(false, 8, "settings-range-controls");
        offset_controls.set_valign(gtk::Align::Center);
        offset_controls.append(&scale_widget);
        offset_controls.append(&offset_entry);
        offset_row.add_suffix(&offset_controls);
        group.add(&offset_row);

        let reset = gtk::Button::with_label("中央に揃える");
        reset.set_valign(gtk::Align::Center);
        let reset_row = adw::ActionRow::builder().title("位置を揃える").build();
        reset_row.add_suffix(&reset);
        group.add(&reset_row);

        let save = gtk::Button::with_label("この配置にする");
        save.set_valign(gtk::Align::Center);
        save.add_css_class("suggested-action");
        save.set_sensitive(false);
        let save_row = adw::ActionRow::builder()
            .title("配置を適用")
            .subtitle("図のとおりに変わる")
            .build();
        save_row.add_suffix(&save);
        group.add(&save_row);

        let syncing = Rc::new(Cell::new(false));
        let initializing = Rc::new(Cell::new(true));

        let current_side = {
            let side_row = side_row.clone();
            move || -> &'static str {
                sides
                    .get(side_row.selected() as usize)
                    .map(|(v, _)| *v)
                    .unwrap_or("right")
            }
        };

        let limits = {
            let current_side = current_side.clone();
            move || -> (i32, i32, &'static str, &'static str) {
                match current_side() {
                    "right" | "left" => (-oh + 1, bh - 1, "上下のずれ", "0 で上端がそろう"),
                    _ => (-ow + 1, bw - 1, "左右のずれ", "0 で左端がそろう"),
                }
            }
        };

        let refresh_range = {
            let limits = limits.clone();
            let offset_row = offset_row.clone();
            let scale_widget = scale_widget.clone();
            let offset_entry = offset_entry.clone();
            let syncing = Rc::clone(&syncing);
            move |keep: Option<i32>| {
                let (low, high, title, note) = limits();
                offset_row.set_title(title);
                offset_row.set_subtitle(&format!("{note} ({low} 〜 {high})"));
                let value = f64::from(keep.unwrap_or(initial_offset).clamp(low, high));
                let low_f = f64::from(low);
                let high_f = f64::from(high);
                syncing.set(true);
                for adj in [scale_widget.adjustment(), offset_entry.adjustment()] {
                    adj.set_lower(low_f.min(adj.lower()));
                    adj.set_upper(high_f.max(adj.upper()));
                    adj.set_value(value);
                    adj.set_lower(low_f);
                    adj.set_upper(high_f);
                }
                syncing.set(false);
            }
        };

        let redraw = {
            let current_side = current_side.clone();
            let scale_widget = scale_widget.clone();
            let preview_area = preview_area.clone();
            let preview_rects = Rc::clone(&preview_rects);
            let base_name = base_name.clone();
            let other_name = other_name.clone();
            move || {
                let side_now = current_side();
                let shift = scale_widget.value() as i32;
                let other_xy = match side_now {
                    "right" => (bw, shift),
                    "left" => (-ow, shift),
                    "top" => (shift, -oh),
                    _ => (shift, bh),
                };
                *preview_rects.borrow_mut() = vec![
                    PreviewRect {
                        x: 0,
                        y: 0,
                        w: bw,
                        h: bh,
                        name: base_name.clone(),
                        primary: true,
                    },
                    PreviewRect {
                        x: other_xy.0,
                        y: other_xy.1,
                        w: ow,
                        h: oh,
                        name: other_name.clone(),
                        primary: false,
                    },
                ];
                preview_area.queue_draw();
            }
        };

        refresh_range(None);
        redraw();
        initializing.set(false);

        let on_change = {
            let redraw = redraw.clone();
            let save = save.clone();
            let save_row = save_row.clone();
            let initializing = Rc::clone(&initializing);
            move || {
                redraw();
                if initializing.get() {
                    return;
                }
                save.set_sensitive(true);
                save_row.set_subtitle("まだ画面に反映していない");
            }
        };

        let refresh_side = refresh_range.clone();
        let on_change_side = on_change.clone();
        side_row.connect_selected_notify(move |_| {
            refresh_side(Some(0));
            on_change_side();
        });

        let syncing_scale = Rc::clone(&syncing);
        let entry_from_scale = offset_entry.clone();
        let on_change_scale = on_change.clone();
        scale_widget.connect_value_changed(move |s| {
            if !syncing_scale.get() {
                syncing_scale.set(true);
                entry_from_scale.set_value(s.value());
                syncing_scale.set(false);
            }
            on_change_scale();
        });

        let syncing_entry = Rc::clone(&syncing);
        let scale_from_entry = scale_widget.clone();
        let on_change_entry = on_change.clone();
        offset_entry.connect_value_changed(move |e| {
            if !syncing_entry.get() {
                syncing_entry.set(true);
                scale_from_entry.set_value(e.value());
                syncing_entry.set(false);
            }
            on_change_entry();
        });

        let current_side_reset = current_side.clone();
        let scale_reset = scale_widget.clone();
        let entry_reset = offset_entry.clone();
        let syncing_reset = Rc::clone(&syncing);
        reset.connect_clicked(move |_| {
            let chosen = current_side_reset();
            let centered = match chosen {
                "right" | "left" => (bh - oh) / 2,
                _ => (bw - ow) / 2,
            };
            scale_reset.set_value(f64::from(centered));
            if !syncing_reset.get() {
                syncing_reset.set(true);
                entry_reset.set_value(scale_reset.value());
                syncing_reset.set(false);
            }
        });

        let logical_save = logical.to_vec();
        let monitors_save = monitors.to_vec();
        let base_conn = base.0;
        let other_conn = other.0;
        let current_side_save = current_side;
        let scale_save = scale_widget;
        let root_save = self.root.clone();
        let save_btn_cb = save.clone();
        let save_row_cb = save_row;
        save.connect_clicked(move |_| {
            let shift = scale_save.value() as i32;
            let side_now = current_side_save();
            let mut transforms: HashMap<String, u32> = HashMap::new();
            for (_, _, _, t, _, mons, _) in &logical_save {
                for m in mons {
                    transforms.insert(m.0.clone(), *t);
                }
            }
            let bt = transforms.get(&base_conn).copied().unwrap_or(0);
            let ot = transforms.get(&other_conn).copied().unwrap_or(0);
            let (bw_s, bh_s) = logical_size(&base_conn, bt, &monitors_save);
            let (ow_s, oh_s) = logical_size(&other_conn, ot, &monitors_save);
            let (bp, op) = compute_placement_positions(side_now, shift, bw_s, bh_s, ow_s, oh_s);
            let mut positions: HashMap<String, (i32, i32)> = HashMap::new();
            positions.insert(base_conn.clone(), bp);
            positions.insert(other_conn.clone(), op);

            let mut payload: Vec<ApplyLogicalItem> = Vec::new();
            for (_, _, scale, transform, primary, mons, _) in &logical_save {
                let mut infos = Vec::new();
                for m in mons {
                    if let Some(cur) = current_mode(modes_of(&monitors_save, &m.0)) {
                        infos.push((m.0.clone(), cur.0.clone()));
                    }
                }
                let conn = mons.first().map(|m| m.0.as_str()).unwrap_or("");
                let (nx, ny) = positions.get(conn).copied().unwrap_or((0, 0));
                payload.push((nx, ny, *scale, *transform, *primary, infos));
            }
            if let Some(err) = apply_config(&payload, PERSISTENT) {
                helpers::show_error_for(&root_save, "画面の設定を変えられなかった", &err);
                return;
            }
            save_btn_cb.set_sensitive(false);
            save_row_cb.set_subtitle("反映した");
        });

        group
    }
}

pub fn build_displays_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let state = Rc::new(DisplaysState {
        root: root.clone(),
        page: RefCell::new(None),
        rebuilding: Cell::new(false),
    });
    state.rebuild();

    let sub_id: Rc<RefCell<Option<(gio::DBusConnection, gio::SignalSubscriptionId)>>> =
        Rc::new(RefCell::new(None));
    if let Some(bus) = session_bus() {
        let state_sig = Rc::clone(&state);
        let id = bus.signal_subscribe(
            None,
            Some(BUS_NAME),
            Some("MonitorsChanged"),
            Some(BUS_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, _| {
                let st = Rc::clone(&state_sig);
                glib::idle_add_local_once(move || st.rebuild());
            },
        );
        *sub_id.borrow_mut() = Some((bus, id));
    }

    root.connect_unrealize(move |_| {
        if let Some((bus, id)) = sub_id.borrow_mut().take() {
            bus.signal_unsubscribe(id);
        }
    });

    root
}
