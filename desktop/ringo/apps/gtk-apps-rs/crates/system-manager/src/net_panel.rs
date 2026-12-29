//! Network Security GTK4 panel (paired with `apps/services-rs/`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::f64::consts::TAU;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use app_common::{clear_box, clear_listbox, make_box, make_label};
use chrono::{DateTime, Local, TimeZone};
use pango::EllipsizeMode;
use serde_json::{json, Value};

use crate::net_core::Collector;
use crate::scale::{scaled_i32, scaled_spacing, LayoutState, MAX_SCALE, MIN_SCALE};
use crate::speedtest::{run_test, SpeedProgress, SpeedResult, MAX_DOWNLOAD_BYTES, MAX_UPLOAD_BYTES};

pub const APP_ID: &str = "io.github.hatake716.SystemManager";

fn bytes_text(value: Option<u64>) -> String {
    let Some(v) = value else {
        return "取得不可".to_string();
    };
    let mut num = v as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if num.abs() < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{num:.0} B")
            } else {
                format!("{num:.1} {unit}")
            };
        }
        num /= 1024.0;
    }
    unreachable!()
}

fn rate_text(value: Option<f64>) -> String {
    match value {
        None => "—".to_string(),
        Some(v) => format!("{:.2} Mbps", v * 8.0 / 1_000_000.0),
    }
}

fn endpoint_fmt(addr: Option<&str>, port: Option<u64>) -> String {
    let a = addr.filter(|s| !s.is_empty()).unwrap_or("*");
    let p = port.map_or("*".to_string(), |n| n.to_string());
    if a.contains(':') {
        format!("[{a}]:{p}")
    } else {
        format!("{a}:{p}")
    }
}

fn format_ts(ts: Option<f64>) -> String {
    let Some(t) = ts.filter(|x| x.is_finite()) else {
        return "—".to_string();
    };
    let secs = t.trunc() as i64;
    let dt: Option<DateTime<Local>> = Local.timestamp_opt(secs, 0).single();
    dt.map_or_else(|| "—".to_string(), |d| d.format("%m/%d %H:%M:%S").to_string())
}

fn atomic_json(path: &Path, data: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(".network-security-tmp-{}", std::process::id()));
    let mut bytes = serde_json::to_vec_pretty(data).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    {
        let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(&tmp)?;
        f.write_all(&bytes)?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

struct TrafficGraph {
    widget: gtk::DrawingArea,
    history: Rc<RefCell<VecDeque<Option<(f64, f64, f64)>>>>,
    scale: Rc<Cell<f64>>,
}

impl TrafficGraph {
    fn new() -> Self {
        let widget = gtk::DrawingArea::builder()
            .content_height(165)
            .hexpand(true)
            .build();
        let history: Rc<RefCell<VecDeque<Option<(f64, f64, f64)>>>> =
            Rc::new(RefCell::new(VecDeque::with_capacity(180)));
        let scale = Rc::new(Cell::new(MAX_SCALE));
        let h_c = history.clone();
        let sc = scale.clone();
        widget.set_draw_func(move |w, cr, width, height| {
            Self::draw(w, cr, width, height, &h_c.borrow(), sc.get());
        });
        Self {
            widget,
            history,
            scale,
        }
    }

    fn set_scale(&self, scale: f64) {
        let s = if scale.is_finite() {
            scale.clamp(MIN_SCALE, MAX_SCALE)
        } else {
            MAX_SCALE
        };
        let target_h = scaled_i32(165, s, 100);
        if self.widget.content_height() != target_h {
            self.widget.set_content_height(target_h);
        }
        if (self.scale.get() - s).abs() >= 1e-4 {
            self.scale.set(s);
            self.widget.queue_draw();
        }
    }

    fn push(&self, item: Option<(f64, f64, f64)>) {
        let mut h = self.history.borrow_mut();
        if h.len() >= 180 {
            h.pop_front();
        }
        h.push_back(item);
        self.widget.queue_draw();
    }

    fn draw(
        widget: &gtk::DrawingArea,
        cr: &cairo::Context,
        width: i32,
        height: i32,
        values: &VecDeque<Option<(f64, f64, f64)>>,
        scale: f64,
    ) {
        let w = width as f64;
        let h = height as f64;
        let padding = (8.0 * scale).max(5.0);
        let top = (24.0 * scale).max(18.0);
        let bottom = h - (24.0 * scale).max(18.0);
        let extent = (bottom - top).max(1.0);

        let max_val = values
            .iter()
            .flatten()
            .map(|x| x.1.max(x.2))
            .fold(100_000.0f64, f64::max)
            * 1.15;
        let now_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let newest = values.iter().rev().flatten().next().map_or(now_epoch, |v| v.0);

        let color = widget.color();
        cr.set_source_rgba(color.red() as f64, color.green() as f64, color.blue() as f64, 0.09);
        cr.set_line_width(1.0);
        for i in 0..4 {
            let y = top + extent * (i as f64) / 3.0;
            cr.move_to(padding, y);
            cr.line_to(w - padding, y);
        }
        let _ = cr.stroke();

        cr.set_source_rgba(color.red() as f64, color.green() as f64, color.blue() as f64, 0.55);
        cr.select_font_face("Geist", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        let font_size = (10.0 * scale).max(8.5);
        cr.set_font_size(font_size);
        cr.move_to(padding, (top - 9.0).max(10.0));
        let _ = cr.show_text(&rate_text(Some(max_val)));
        cr.move_to(padding, h - 3.0);
        let _ = cr.show_text("180 s");
        cr.move_to((w - (38.0 * scale).max(30.0)).max(padding), h - 3.0);
        let _ = cr.show_text("now");

        let is_dark = adw::StyleManager::default().is_dark();
        let rx_rgb = if is_dark { (0.04, 0.52, 1.00) } else { (0.00, 0.53, 1.00) };
        let tx_rgb = if is_dark { (0.49, 0.48, 1.00) } else { (0.35, 0.34, 0.84) };
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);

        for (is_tx, rgb) in [(false, rx_rgb), (true, tx_rgb)] {
            let mut runs: Vec<Vec<(f64, f64)>> = Vec::new();
            let mut run: Vec<(f64, f64)> = Vec::new();
            for entry in values {
                let Some(&(ts, rx, tx)) = entry.as_ref() else {
                    if !run.is_empty() {
                        runs.push(std::mem::take(&mut run));
                    }
                    continue;
                };
                if newest - ts > 180.0 {
                    continue;
                }
                let x = w - padding - (newest - ts) / 180.0 * (w - 2.0 * padding);
                let v = if is_tx { tx } else { rx };
                let y = bottom - v / max_val * extent;
                run.push((x, y));
            }
            if !run.is_empty() {
                runs.push(run);
            }
            let grad = cairo::LinearGradient::new(0.0, top, 0.0, bottom);
            grad.add_color_stop_rgba(0.0, rgb.0, rgb.1, rgb.2, 0.22);
            grad.add_color_stop_rgba(1.0, rgb.0, rgb.1, rgb.2, 0.0);
            for r in runs {
                cr.move_to(r[0].0, bottom);
                for &(x, y) in &r {
                    cr.line_to(x, y);
                }
                cr.line_to(r.last().unwrap().0, bottom);
                cr.close_path();
                let _ = cr.set_source(&grad);
                let _ = cr.fill();

                cr.set_source_rgba(rgb.0, rgb.1, rgb.2, 0.96);
                cr.set_line_width(2.0);
                if r.len() == 1 {
                    cr.arc(r[0].0, r[0].1, 2.5, 0.0, TAU);
                    let _ = cr.fill();
                } else {
                    cr.move_to(r[0].0, r[0].1);
                    for &(x, y) in &r[1..] {
                        cr.line_to(x, y);
                    }
                    let _ = cr.stroke();
                }
            }
        }
    }
}

struct DirWidgets {
    controls: gtk::Box,
    search: gtk::SearchEntry,
    local: gtk::CheckButton,
    count: gtk::Label,
    rows: gtk::ListBox,
    items: RefCell<Vec<Value>>,
}

pub struct NetworkPanel {
    pub widget: gtk::Box,
    pub toolbar: gtk::Box,
    collector: Arc<Mutex<Collector>>,
    snapshot: RefCell<Value>,
    busy: Cell<bool>,
    paused: Cell<bool>,
    closed: Cell<bool>,
    speed_cancel: RefCell<Option<(Arc<AtomicBool>, gio::Cancellable)>>,
    speed_result: RefCell<Option<Value>>,
    history_path: PathBuf,
    timer_id: RefCell<Option<glib::SourceId>>,

    page_contents: Vec<gtk::Box>,
    live_label: gtk::Label,
    stack: gtk::Stack,
    status_card: gtk::Box,
    status_icon: gtk::Image,
    status_title: gtk::Label,
    status_detail: gtk::Label,
    metrics_row: gtk::FlowBox,
    metrics: HashMap<&'static str, gtk::Label>,
    graph: TrafficGraph,
    interface_box: gtk::Box,
    health_label: gtk::Label,

    send_widgets: Rc<DirWidgets>,
    receive_widgets: Rc<DirWidgets>,

    alert_health: gtk::Label,
    alert_box: gtk::Box,

    start_button: gtk::Button,
    cancel_button: gtk::Button,
    progress: gtk::ProgressBar,
    speed_message: gtk::Label,
    sp_results: gtk::FlowBox,
    speed_values: HashMap<&'static str, gtk::Label>,
    speed_history: gtk::Box,
}

impl NetworkPanel {
    fn ns_page(title: &str, subtitle: &str) -> (gtk::ScrolledWindow, gtk::Box) {
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let clamp = adw::Clamp::builder()
            .maximum_size(960)
            .tightening_threshold(600)
            .build();
        let content = make_box(true, 16, "sm-page");
        let heading = make_box(true, 4, "");
        heading.append(&make_label(title, "sm-page-title", true, false, false));
        heading.append(&make_label(subtitle, "sm-page-subtitle", true, false, false));
        content.append(&heading);
        clamp.set_child(Some(&content));
        scroll.set_child(Some(&clamp));
        (scroll, content)
    }

    fn ns_card(title: &str, detail: &str, tone: &[&str]) -> (gtk::Box, gtk::Label) {
        let card = make_box(true, 6, "sm-card sm-metric-card");
        card.set_hexpand(true);
        card.append(&make_label(title, "sm-caption", true, false, false));
        let mut val_cls = vec!["sm-metric-value"];
        val_cls.extend_from_slice(tone);
        let number = make_label("—", &val_cls.join(" "), false, false, false);
        card.append(&number);
        if !detail.is_empty() {
            card.append(&make_label(detail, "sm-caption", true, false, false));
        }
        (card, number)
    }

    pub fn new() -> Rc<Self> {
        let state_home = std::env::var_os("XDG_STATE_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| glib::home_dir().join(".local/state"));
        let history_path = state_home.join("network-security/speed-history.json");

        let widget = make_box(true, 0, "");
        let toolbar = make_box(false, 6, "");
        toolbar.set_valign(gtk::Align::Center);
        let live_label = make_label("● 取得中", "sm-toolbar-pill", false, false, true);
        live_label.set_max_width_chars(16);
        live_label.set_valign(gtk::Align::Center);
        toolbar.append(&live_label);
        let pause_button = gtk::ToggleButton::builder()
            .icon_name("media-playback-pause-symbolic")
            .tooltip_text("監視表示を一時停止")
            .build();
        pause_button.add_css_class("flat");
        pause_button.add_css_class("sm-toolbar-btn");
        toolbar.append(&pause_button);
        let export_btn = gtk::Button::from_icon_name("document-save-symbolic");
        export_btn.add_css_class("flat");
        export_btn.add_css_class("sm-toolbar-btn");
        export_btn.set_tooltip_text(Some("現在の観測結果を JSON に保存"));
        toolbar.append(&export_btn);

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .hexpand(true)
            .vexpand(true)
            .build();

        // Overview page
        let (ov_scroll, ov_content) = Self::ns_page(
            "通信の状況",
            "送受信と検知の状況を、このPCの実データで確認できます。",
        );
        let status_card = make_box(false, 14, "sm-status-banner ok");
        status_card.set_valign(gtk::Align::Center);
        let shield = gtk::Image::from_icon_name("security-high-symbolic");
        shield.set_pixel_size(28);
        shield.set_valign(gtk::Align::Center);
        status_card.append(&shield);
        let words = make_box(true, 3, "");
        words.set_hexpand(true);
        let status_title = make_label("監視を開始しています", "sm-section-title", true, false, false);
        let status_detail = make_label(
            "接続・インターフェース・拒否ログを確認中",
            "sm-muted",
            true,
            false,
            false,
        );
        words.append(&status_title);
        words.append(&status_detail);
        status_card.append(&words);
        ov_content.append(&status_card);

        let metrics_row = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(4)
            .homogeneous(true)
            .row_spacing(12)
            .column_spacing(12)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        let mut metrics = HashMap::new();
        for (key, title, detail, tone) in [
            ("rx", "↓ 受信速度", "物理インターフェース合計", &["blue"][..]),
            ("tx", "↑ 送信速度", "物理インターフェース合計", &["indigo"][..]),
            ("connections", "接続数", "TCP / UDP・待受を除く", &[][..]),
            ("review", "要確認", "検知理由を確認できます", &[][..]),
        ] {
            let (card, val) = Self::ns_card(title, detail, tone);
            metrics_row.append(&card);
            if let Some(child) = card.parent().and_downcast::<gtk::FlowBoxChild>() {
                child.set_focusable(false);
            }
            metrics.insert(key, val);
        }
        ov_content.append(&metrics_row);

        let chart_card = make_box(true, 12, "sm-card");
        let chart_hdr = make_box(false, 14, "");
        let c_title = make_label("トラフィック", "sm-section-title", false, false, true);
        c_title.set_hexpand(true);
        chart_hdr.append(&c_title);
        chart_hdr.append(&make_label("● 受信", "sm-legend-rx sm-caption", false, false, false));
        chart_hdr.append(&make_label("● 送信", "sm-legend-tx sm-caption", false, false, false));
        chart_card.append(&chart_hdr);
        let graph = TrafficGraph::new();
        chart_card.append(&graph.widget);
        ov_content.append(&chart_card);

        ov_content.append(&make_label("ネットワークインターフェース", "sm-section-title", true, false, false));
        let interface_box = make_box(true, 0, "sm-grouped-list");
        ov_content.append(&interface_box);
        let health_label = make_label("", "sm-caption", true, true, false);
        ov_content.append(&health_label);
        ov_content.append(&make_label(
            "観測結果は安全性の保証ではありません。暗号化の有無や通信内容は解析せず、ポート番号だけで安全とは判定しません。",
            "sm-caption",
            true,
            false,
            false,
        ));
        stack.add_named(&ov_scroll, Some("overview"));

        let build_conn_page = |sending: bool| -> (gtk::ScrolledWindow, gtk::Box, Rc<DirWidgets>) {
            let (scroll, content) = Self::ns_page(
                if sending { "送信の詳細" } else { "受信の詳細" },
                if sending {
                    "各接続の送信先・プロセス・送信量を確認します。"
                } else {
                    "各接続の受信元・プロセス・受信量を確認します。"
                },
            );
            content.append(&make_label(
                "接続では送受信の両方が発生します。両画面に同じ接続を表示し、それぞれの転送方向で並べ替えます。接続を開始した側は、待受情報から分かる範囲で示します。",
                "sm-caption",
                true,
                false,
                false,
            ));
            let controls = make_box(false, 12, "");
            controls.set_valign(gtk::Align::Center);
            let search = gtk::SearchEntry::builder()
                .placeholder_text("IP・ポート・アプリ名で絞り込み")
                .hexpand(true)
                .build();
            controls.append(&search);
            let local = gtk::CheckButton::with_label("ローカル・待受も表示");
            controls.append(&local);
            content.append(&controls);
            let count = make_label("取得中", "sm-caption", true, false, false);
            content.append(&count);
            let rows = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .build();
            rows.add_css_class("sm-grouped-list");
            rows.add_css_class("sm-conn-list");
            content.append(&rows);
            (
                scroll,
                content,
                Rc::new(DirWidgets {
                    controls,
                    search,
                    local,
                    count,
                    rows,
                    items: RefCell::new(Vec::new()),
                }),
            )
        };
        let (send_scroll, send_content, send_widgets) = build_conn_page(true);
        let (recv_scroll, recv_content, receive_widgets) = build_conn_page(false);
        stack.add_named(&send_scroll, Some("send"));
        stack.add_named(&recv_scroll, Some("receive"));

        // Alerts page
        let (al_scroll, al_content) =
            Self::ns_page("不審な通信", "判定の根拠を確認し、必要な対応を判断できます。");
        let note_card = make_box(true, 6, "sm-card");
        note_card.append(&make_label("理由を添えた検知", "sm-section-title", true, false, false));
        note_card.append(&make_label(
            "外部向けの待受、平文サービスの可能性、拒否ログの集中などを確認します。検知は悪意の断定ではありません。既存のファイアウォールと通知の設定を維持します。",
            "sm-muted",
            true,
            false,
            false,
        ));
        al_content.append(&note_card);
        let alert_health = make_label("拒否ログの状態を確認中", "sm-caption", true, false, false);
        al_content.append(&alert_health);
        let alert_box = make_box(true, 10, "");
        al_content.append(&alert_box);
        stack.add_named(&al_scroll, Some("alerts"));

        // Speed page
        let (sp_scroll, sp_content) = Self::ns_page(
            "通信速度の測定",
            "現在の通信量と、インターネットへの実測速度を分けて確認します。",
        );
        let sp_info = make_box(true, 12, "sm-card");
        sp_info.append(&make_label("Cloudflare への HTTPS 測定", "sm-section-title", true, false, false));
        sp_info.append(&make_label(
            &format!(
                "開始すると受信 最大 {}・送信 最大 {} の測定用データを転送します。ファイルや通信内容は送信しません。測定先には接続元IPが伝わります。",
                bytes_text(Some(MAX_DOWNLOAD_BYTES as u64)),
                bytes_text(Some(MAX_UPLOAD_BYTES as u64)),
            ),
            "sm-muted",
            true,
            false,
            false,
        ));
        let buttons = make_box(false, 10, "");
        let start_button = gtk::Button::with_label("測定を開始");
        start_button.add_css_class("suggested-action");
        let cancel_button = gtk::Button::with_label("中止");
        cancel_button.set_sensitive(false);
        buttons.append(&start_button);
        buttons.append(&cancel_button);
        sp_info.append(&buttons);
        let progress = gtk::ProgressBar::builder().show_text(true).text("未測定").build();
        progress.add_css_class("sm-speed-progress");
        sp_info.append(&progress);
        let speed_message = make_label(
            "手動で開始したときだけ測定します。",
            "sm-caption",
            true,
            false,
            false,
        );
        sp_info.append(&speed_message);
        sp_content.append(&sp_info);

        let sp_results = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(4)
            .homogeneous(true)
            .row_spacing(12)
            .column_spacing(12)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        let mut speed_values = HashMap::new();
        for (key, title, tone) in [
            ("download_mbps", "↓ ダウンロード", &["blue"][..]),
            ("upload_mbps", "↑ アップロード", &["indigo"][..]),
            ("latency_ms", "応答時間", &[][..]),
            ("jitter_ms", "ジッター", &[][..]),
        ] {
            let (card, val) = Self::ns_card(title, "", tone);
            sp_results.append(&card);
            if let Some(child) = card.parent().and_downcast::<gtk::FlowBoxChild>() {
                child.set_focusable(false);
            }
            speed_values.insert(key, val);
        }
        sp_content.append(&sp_results);
        sp_content.append(&make_label(
            "単一のHTTPS接続による目安です。測定サーバー、回線の混雑、他のアプリの通信で結果が変わります。応答時間にはHTTPS要求の処理時間を含みます。",
            "sm-caption",
            true,
            false,
            false,
        ));
        sp_content.append(&make_label("このPCでの測定履歴", "sm-section-title", true, false, false));
        let speed_history = make_box(true, 0, "sm-grouped-list");
        sp_content.append(&speed_history);
        stack.add_named(&sp_scroll, Some("speed"));

        widget.append(&stack);

        let page_contents = vec![ov_content, send_content, recv_content, al_content, sp_content];

        let panel = Rc::new(Self {
            widget,
            toolbar,
            collector: Arc::new(Mutex::new(Collector::new())),
            snapshot: RefCell::new(Value::Null),
            busy: Cell::new(false),
            paused: Cell::new(false),
            closed: Cell::new(false),
            speed_cancel: RefCell::new(None),
            speed_result: RefCell::new(None),
            history_path,
            timer_id: RefCell::new(None),
            page_contents,
            live_label,
            stack,
            status_card,
            status_icon: shield,
            status_title,
            status_detail,
            metrics_row,
            metrics,
            graph,
            interface_box,
            health_label,
            send_widgets: send_widgets.clone(),
            receive_widgets: receive_widgets.clone(),
            alert_health,
            alert_box,
            start_button: start_button.clone(),
            cancel_button: cancel_button.clone(),
            progress,
            speed_message,
            sp_results,
            speed_values,
            speed_history,
        });

        panel.update_speed_history();

        {
            let p = panel.clone();
            pause_button.connect_toggled(move |b| p.toggle_pause(b));
        }
        {
            let p = panel.clone();
            export_btn.connect_clicked(move |_| p.export());
        }
        for (dir, dw) in [("send", send_widgets), ("receive", receive_widgets)] {
            let p1 = panel.clone();
            dw.search.connect_search_changed(move |_| p1.update_connections(dir));
            let p2 = panel.clone();
            dw.local.connect_toggled(move |_| p2.update_connections(dir));
            let p3 = panel.clone();
            let dir_owned = dir.to_string();
            dw.rows.connect_row_activated(move |_, row| {
                p3.show_connection(&dir_owned, row.index());
            });
        }
        {
            let p = panel.clone();
            start_button.connect_clicked(move |_| p.start_speed());
        }
        {
            let p = panel.clone();
            cancel_button.connect_clicked(move |_| {
                if let Some((ref flag, ref canc)) = *p.speed_cancel.borrow() {
                    flag.store(true, Ordering::Release);
                    canc.cancel();
                }
            });
        }

        panel
    }

    pub fn apply_layout(&self, state: LayoutState) {
        self.live_label.set_visible(state.content_width >= 430);
        self.toolbar
            .set_spacing(scaled_spacing(6, state.scale, 4));
        self.status_icon
            .set_pixel_size(scaled_i32(28, state.scale, 20));
        self.graph.set_scale(state.scale);

        let cols = if state.content_width < 340 {
            1
        } else if state.content_width < 760 {
            2
        } else {
            4
        };
        let gap = scaled_spacing(12, state.scale, 7) as u32;
        for flow in [&self.metrics_row, &self.sp_results] {
            flow.set_max_children_per_line(cols);
            flow.set_row_spacing(gap);
            flow.set_column_spacing(gap);
        }

        let stacked_ctrl = state.content_width < 480;
        for dw in [&self.send_widgets, &self.receive_widgets] {
            dw.controls.set_orientation(if stacked_ctrl {
                gtk::Orientation::Vertical
            } else {
                gtk::Orientation::Horizontal
            });
            dw.controls
                .set_spacing(scaled_spacing(12, state.scale, 6));
        }

        let page_sp = scaled_spacing(16, state.scale, 8);
        for page in &self.page_contents {
            page.set_spacing(page_sp);
        }
    }

    pub fn start(self: &Rc<Self>) {
        if self.timer_id.borrow().is_some() {
            return;
        }
        self.poll();
        let p = self.clone();
        let id = glib::timeout_add_seconds_local(2, move || {
            if p.closed.get() {
                glib::ControlFlow::Break
            } else {
                p.poll();
                glib::ControlFlow::Continue
            }
        });
        *self.timer_id.borrow_mut() = Some(id);
    }

    pub fn navigate(&self, name: &str) {
        self.stack.set_visible_child_name(name);
    }

    fn toggle_pause(self: &Rc<Self>, btn: &gtk::ToggleButton) {
        let paused = btn.is_active();
        self.paused.set(paused);
        btn.set_icon_name(if paused {
            "media-playback-start-symbolic"
        } else {
            "media-playback-pause-symbolic"
        });
        btn.set_tooltip_text(Some(if paused {
            "監視表示を再開"
        } else {
            "監視表示を一時停止"
        }));
        self.live_label.set_label(if paused {
            "Ⅱ 一時停止"
        } else {
            "● 2秒更新"
        });
        if !paused {
            self.poll();
        }
    }

    fn poll(self: &Rc<Self>) {
        if self.closed.get() || self.busy.get() || self.paused.get() {
            return;
        }
        self.busy.set(true);
        let coll = self.collector.clone();
        let this = self.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<Value, String>>();
        std::thread::Builder::new()
            .name("network-observer".into())
            .spawn(move || {
                let res = coll
                    .lock()
                    .map(|mut c| c.sample())
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            })
            .ok();

        glib::timeout_add_local(Duration::from_millis(50), move || {
            match rx.try_recv() {
                Ok(Ok(sample)) => {
                    this.accept_sample(Some(sample), None);
                    glib::ControlFlow::Break
                }
                Ok(Err(e)) => {
                    this.accept_sample(None, Some(&e));
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    this.accept_sample(None, Some("worker failed"));
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn accept_sample(&self, sample_opt: Option<Value>, error: Option<&str>) {
        self.busy.set(false);
        if self.closed.get() || self.paused.get() {
            return;
        }
        if let Some(err) = error {
            self.live_label.set_label("● 取得エラー");
            self.status_title.set_label("観測情報を更新できません");
            self.status_detail.set_label(err);
            self.graph.push(None);
            return;
        }
        let Some(sample) = sample_opt else {
            return;
        };
        *self.snapshot.borrow_mut() = sample.clone();
        self.live_label.set_label("● 2秒更新");

        let totals = &sample["totals"];
        let health = &sample["health"];
        let conn_ok = health["connections"]["state"].as_str() == Some("ok");
        let iface_ok = health["interfaces"]["state"].as_str() == Some("ok");
        let empty = Vec::new();
        let conns = sample["connections"].as_array().unwrap_or(&empty);
        let active_n = conns
            .iter()
            .filter(|c| c["origin"].as_str() != Some("listener"))
            .count();
        let alerts = sample["alerts"].as_array().unwrap_or(&empty);
        let review_n = alerts
            .iter()
            .filter(|a| matches!(a["severity"].as_str(), Some("review" | "warning" | "high")))
            .count();

        self.metrics["rx"].set_label(&if iface_ok {
            rate_text(totals["rx_bps"].as_f64())
        } else {
            "取得不可".into()
        });
        self.metrics["tx"].set_label(&if iface_ok {
            rate_text(totals["tx_bps"].as_f64())
        } else {
            "取得不可".into()
        });
        self.metrics["connections"].set_label(&if conn_ok {
            active_n.to_string()
        } else {
            "取得不可".into()
        });
        self.metrics["review"].set_label(&if conn_ok {
            review_n.to_string()
        } else {
            "取得不完全".into()
        });

        let incomplete = ["interfaces", "connections", "protection"]
            .iter()
            .any(|k| health[*k]["state"].as_str() != Some("ok"))
            || !matches!(health["firewall"]["state"].as_str(), Some("ok" | "disabled"));
        let prot_inactive = health["protection"]["state"].as_str() == Some("inactive");
        let title_str = if prot_inactive {
            "ファイアウォールの状態を確認してください".into()
        } else if incomplete {
            "一部の情報を取得できません".into()
        } else if review_n > 0 {
            format!("{review_n} 件の確認事項があります")
        } else {
            "通信を監視しています".into()
        };
        self.status_title.set_label(&title_str);
        self.status_detail.set_label(if incomplete || review_n > 0 {
            "「不審な通信」と下部の観測状態を確認してください。"
        } else {
            "現在の観測範囲で要確認の検知はありません。"
        });
        self.status_card.remove_css_class("ok");
        self.status_card.remove_css_class("attention");
        if incomplete || review_n > 0 {
            self.status_card.add_css_class("attention");
            self.status_icon.set_icon_name(Some("security-medium-symbolic"));
        } else {
            self.status_card.add_css_class("ok");
            self.status_icon.set_icon_name(Some("security-high-symbolic"));
        }

        let point = if iface_ok && totals["rx_bps"].as_f64().is_some() {
            Some((
                sample["sampled_at"].as_f64().unwrap_or(0.0),
                totals["rx_bps"].as_f64().unwrap_or(0.0),
                totals["tx_bps"].as_f64().unwrap_or(0.0),
            ))
        } else {
            None
        };
        self.graph.push(point);

        clear_box(&self.interface_box);
        if let Some(ifaces) = sample["interfaces"].as_array() {
            for iface in ifaces {
                let row = make_box(false, 12, "sm-list-row");
                row.set_valign(gtk::Align::Center);
                let left = make_box(true, 2, "");
                left.set_hexpand(true);
                let name = make_label(iface["name"].as_str().unwrap_or(""), "sm-detail semibold", false, false, true);
                left.append(&name);
                let included = iface["included_in_totals"].as_bool().unwrap_or(false);
                let link_state = match iface["up"].as_bool() {
                    None => "状態不明",
                    Some(true) => "接続中",
                    Some(false) => "未接続",
                };
                let kind_label = match iface["kind"].as_str() {
                    Some("wifi") => "Wi-Fi · ",
                    Some("ethernet") => "有線 · ",
                    Some("loopback") => "ループバック · ",
                    Some("virtual") => "仮想 · ",
                    _ => "",
                };
                let inc_s = if included { "合計に含む" } else { "合計から除外" };
                let det = make_label(
                    &format!("{kind_label}{link_state} · {inc_s}"),
                    "sm-caption",
                    true,
                    false,
                    false,
                );
                left.append(&det);
                row.append(&left);

                let right = make_box(true, 2, "");
                right.set_valign(gtk::Align::Center);
                right.set_halign(gtk::Align::End);
                let rx_l = make_label(
                    &format!("↓ {}", rate_text(iface["rx_bps"].as_f64())),
                    "sm-caption sm-mono",
                    false,
                    false,
                    false,
                );
                rx_l.set_xalign(1.0);
                let tx_l = make_label(
                    &format!("↑ {}", rate_text(iface["tx_bps"].as_f64())),
                    "sm-caption sm-mono",
                    false,
                    false,
                    false,
                );
                tx_l.set_xalign(1.0);
                right.append(&rx_l);
                right.append(&tx_l);
                row.append(&right);
                self.interface_box.append(&row);
            }
        }
        let detail_lines: Vec<String> = [
            ("interfaces", "転送量"),
            ("connections", "接続"),
            ("firewall", "拒否ログ"),
            ("protection", "ファイアウォール"),
        ]
        .iter()
        .map(|(k, title)| format!("{title}: {}", health[*k]["detail"].as_str().unwrap_or("取得不可")))
        .collect();
        self.health_label.set_label(&format!(
            "観測状態  ·  {}\n{}",
            format_ts(sample["sampled_at"].as_f64()),
            detail_lines.join("\n")
        ));

        self.update_connections("send");
        self.update_connections("receive");
        self.update_alerts();
    }

    fn update_connections(&self, direction: &str) {
        let snap = self.snapshot.borrow();
        if snap.is_null() {
            return;
        }
        let dw = if direction == "send" {
            &self.send_widgets
        } else {
            &self.receive_widgets
        };
        let query = dw.search.text().trim().to_lowercase();
        let show_local = dw.local.is_active();
        let empty = Vec::new();
        let conns = snap["connections"].as_array().unwrap_or(&empty);

        let mut candidates: Vec<Value> = conns
            .iter()
            .filter(|c| {
                if !show_local
                    && (c["scope"].as_str() == Some("loopback")
                        || c["origin"].as_str() == Some("listener"))
                {
                    return false;
                }
                if !query.is_empty() {
                    let hay = c.to_string().to_lowercase();
                    if !hay.contains(&query) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        let (bps_k, bytes_k) = if direction == "send" {
            ("tx_bps", "tx_bytes")
        } else {
            ("rx_bps", "rx_bytes")
        };
        candidates.sort_by(|a, b| {
            let av = (a[bps_k].as_f64().unwrap_or(0.0), a[bytes_k].as_u64().unwrap_or(0));
            let bv = (b[bps_k].as_f64().unwrap_or(0.0), b[bytes_k].as_u64().unwrap_or(0));
            bv.0.total_cmp(&av.0).then(bv.1.cmp(&av.1))
        });

        clear_listbox(&dw.rows);
        let state = &snap["health"]["connections"];
        if state["state"].as_str() == Some("ok") {
            dw.count.set_label(&format!(
                "{} 接続 · 最大200件を表示 · 行を選択すると詳細を表示",
                candidates.len()
            ));
        } else {
            dw.count.set_label(&format!(
                "接続情報を取得できません: {}",
                state["detail"].as_str().unwrap_or("")
            ));
        }

        candidates.truncate(200);
        for c in &candidates {
            let row = gtk::ListBoxRow::builder().activatable(true).build();
            let line = make_box(false, 10, "sm-conn-row");
            line.set_valign(gtk::Align::Center);
            let icon = if c["origin"].as_str() == Some("listener") {
                "network-server-symbolic"
            } else {
                "application-x-executable-symbolic"
            };
            line.append(&gtk::Image::from_icon_name(icon));
            let text = make_box(true, 3, "");
            text.set_hexpand(true);
            let title = make_label(
                c["process"].as_str().unwrap_or("プロセス情報なし"),
                "sm-detail semibold",
                false,
                false,
                true,
            );
            text.append(&title);
            let remote = endpoint_fmt(c["remote_address"].as_str(), c["remote_port"].as_u64());
            let address = make_label(
                &format!(
                    "{remote}  ·  {}  ·  {}",
                    c["protocol"].as_str().unwrap_or("").to_uppercase(),
                    c["state"].as_str().unwrap_or("")
                ),
                "sm-caption",
                false,
                false,
                false,
            );
            address.set_ellipsize(EllipsizeMode::Middle);
            text.append(&address);
            line.append(&text);

            let stats = make_box(true, 2, "");
            stats.set_valign(gtk::Align::Center);
            let rate_lbl = make_label(&rate_text(c[bps_k].as_f64()), "sm-detail semibold", false, false, false);
            rate_lbl.set_xalign(1.0);
            let byte_lbl = make_label(&bytes_text(c[bytes_k].as_u64()), "sm-caption", false, false, false);
            byte_lbl.set_xalign(1.0);
            stats.append(&rate_lbl);
            stats.append(&byte_lbl);
            line.append(&stats);
            if c["risk"].as_str() == Some("review") {
                let badge = make_label("要確認", "sm-badge warn", false, false, false);
                badge.set_valign(gtk::Align::Center);
                line.append(&badge);
            }
            let chevron = gtk::Image::from_icon_name("go-next-symbolic");
            chevron.add_css_class("sm-chevron");
            line.append(&chevron);
            row.set_child(Some(&line));
            dw.rows.append(&row);
        }
        if candidates.is_empty() {
            let empty_lbl = make_label(
                "表示する接続はありません。フィルターまたは観測状態を確認してください。",
                "sm-muted",
                true,
                false,
                false,
            );
            empty_lbl.set_halign(gtk::Align::Center);
            empty_lbl.set_margin_top(24);
            empty_lbl.set_margin_bottom(24);
            dw.rows.append(&empty_lbl);
        }
        *dw.items.borrow_mut() = candidates;
    }

    fn show_connection(&self, direction: &str, index: i32) {
        if index < 0 {
            return;
        }
        let dw = if direction == "send" {
            &self.send_widgets
        } else {
            &self.receive_widgets
        };
        let items = dw.items.borrow();
        let Some(c) = items.get(index as usize) else {
            return;
        };
        let dialog = adw::Dialog::builder()
            .title("接続の詳細")
            .content_width(600)
            .content_height(560)
            .can_close(true)
            .build();
        dialog.add_css_class("system-manager");
        dialog.add_css_class("system-manager-dialog");

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.add_css_class("sm-dialog-header");
        header.set_show_start_title_buttons(false);
        header.set_show_end_title_buttons(false);
        header.set_title_widget(Some(&adw::WindowTitle::new("接続の詳細", "")));
        let close = gtk::Button::with_label("閉じる");
        header.pack_end(&close);
        let dlg_c = dialog.clone();
        close.connect_clicked(move |_| {
            let _ = dlg_c.close();
        });
        toolbar_view.add_top_bar(&header);

        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let content = make_box(true, 14, "sm-page");
        let heading = make_box(true, 3, "");
        heading.append(&make_label(
            c["process"].as_str().unwrap_or("プロセス情報なし"),
            "sm-page-title",
            true,
            false,
            false,
        ));
        heading.append(&make_label(
            &format!(
                "選択した時点の観測値  ·  {}",
                format_ts(self.snapshot.borrow()["sampled_at"].as_f64())
            ),
            "sm-caption",
            true,
            false,
            false,
        ));
        content.append(&heading);
        let origin_label = match c["origin"].as_str().unwrap_or("") {
            "inbound" => "受信接続（待受情報と一致）",
            "outbound" => "送信接続",
            "listener" => "接続待受",
            _ => "不明",
        };
        let reasons = c["reasons"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "現在の判定条件に該当しません。安全性を保証するものではありません。".into());
        let pid_s = c["pid"]
            .as_i64()
            .map_or_else(|| "取得不可（他ユーザーのプロセスなど）".into(), |p| p.to_string());
        let fields = [
            ("ローカル", endpoint_fmt(c["local_address"].as_str(), c["local_port"].as_u64())),
            ("接続先 / 接続元", endpoint_fmt(c["remote_address"].as_str(), c["remote_port"].as_u64())),
            ("プロトコル / 状態", format!("{} / {}", c["protocol"].as_str().unwrap_or(""), c["state"].as_str().unwrap_or(""))),
            ("プロセスID", pid_s),
            ("サービス / アプリグループ", c["service"].as_str().filter(|s| !s.is_empty()).unwrap_or("取得不可").into()),
            ("接続開始方向", format!("{origin_label} · {}", c["origin_note"].as_str().unwrap_or(""))),
            ("送信", format!("{} / {}", bytes_text(c["tx_bytes"].as_u64()), rate_text(c["tx_bps"].as_f64()))),
            ("受信", format!("{} / {}", bytes_text(c["rx_bytes"].as_u64()), rate_text(c["rx_bps"].as_f64()))),
            ("判定理由", reasons),
        ];
        let kv_list = make_box(true, 0, "sm-grouped-list");
        for (title, val) in fields {
            let group = make_box(true, 3, "sm-list-row");
            group.append(&make_label(title, "sm-caption", false, false, false));
            group.append(&make_label(&val, "sm-detail", true, true, false));
            kv_list.append(&group);
        }
        content.append(&kv_list);
        content.append(&make_label(
            "TCPの転送量はソケット単位のカーネル値です。UDPの転送量や、権限・状態により取得できない値は「取得不可」と表示します。",
            "sm-caption",
            true,
            false,
            false,
        ));
        scroll.set_child(Some(&content));
        toolbar_view.set_content(Some(&scroll));
        dialog.set_child(Some(&toolbar_view));
        dialog.present(Some(&self.widget));
    }

    fn update_alerts(&self) {
        clear_box(&self.alert_box);
        let snap = self.snapshot.borrow();
        let fw = &snap["health"]["firewall"];
        if fw["state"].as_str() == Some("disabled") {
            self.alert_health.set_label(&format!(
                "拒否ログ: {}",
                fw["detail"].as_str().unwrap_or("無効")
            ));
        } else {
            let rec_s = fw["refused_records"]
                .as_u64()
                .map_or("不明".into(), |n| n.to_string());
            let muted_s = fw["muted_records"]
                .as_u64()
                .map_or("不明".into(), |n| n.to_string());
            let win_min = fw["window_seconds"].as_u64().unwrap_or(300) / 60;
            let mut counts = format!("直近 {win_min} 分: 拒否 {rec_s} 件 / 既存設定による通知除外 {muted_s} 件");
            if fw["log_limit_reached"].as_bool().unwrap_or(false) {
                counts.push_str(" · ログ取得上限に到達（一部のみ）");
            }
            self.alert_health.set_label(&format!(
                "拒否ログ: {}\n{counts}\n拒否件数は間引かれたログの記録数です。通信総数ではありません。",
                fw["detail"].as_str().unwrap_or("取得不可")
            ));
        }

        let empty = Vec::new();
        let alerts = snap["alerts"].as_array().unwrap_or(&empty);
        if alerts.is_empty() {
            let card = make_box(true, 8, "sm-card");
            card.append(&make_label("現在の観測範囲で検知はありません", "sm-section-title", true, false, false));
            card.append(&make_label(
                "情報の取得状態は「通信の状況」から確認できます。短時間で終了した通信や解析対象外の通信は含まれません。",
                "sm-muted",
                true,
                false,
                false,
            ));
            self.alert_box.append(&card);
            return;
        }
        for a in alerts.iter().take(100) {
            let card = make_box(true, 8, "sm-card");
            let sev = a["severity"].as_str().unwrap_or("notice");
            let is_rev = matches!(sev, "review" | "warning" | "high");
            let hdr = make_box(false, 10, "");
            hdr.set_valign(gtk::Align::Center);
            let badge = make_label(
                if is_rev { "要確認" } else { "情報" },
                if is_rev { "sm-badge warn" } else { "sm-badge info" },
                false,
                false,
                false,
            );
            badge.set_valign(gtk::Align::Center);
            hdr.append(&badge);
            let title_lbl = make_label(a["title"].as_str().unwrap_or("確認事項"), "sm-section-title", true, false, false);
            title_lbl.set_hexpand(true);
            hdr.append(&title_lbl);
            card.append(&hdr);
            card.append(&make_label(a["detail"].as_str().unwrap_or(""), "sm-muted", true, true, false));
            card.append(&make_label(
                &format!("{}  ·  {}", a["source"].as_str().unwrap_or(""), format_ts(a["timestamp"].as_f64())),
                "sm-caption",
                true,
                false,
                false,
            ));
            self.alert_box.append(&card);
        }
    }

    fn start_speed(self: &Rc<Self>) {
        if self.speed_cancel.borrow().is_some() {
            return;
        }
        let flag = Arc::new(AtomicBool::new(false));
        let cancellable = gio::Cancellable::new();
        *self.speed_cancel.borrow_mut() = Some((flag.clone(), cancellable.clone()));
        self.start_button.set_sensitive(false);
        self.cancel_button.set_sensitive(true);
        *self.speed_result.borrow_mut() = None;
        for v in self.speed_values.values() {
            v.set_label("—");
        }

        enum Msg {
            Prog(SpeedProgress),
            Done(SpeedResult),
        }
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        std::thread::Builder::new()
            .name("https-speed-test".into())
            .spawn(move || {
                let tx_p = tx.clone();
                let res = run_test(
                    Some(&move |p| {
                        let _ = tx_p.send(Msg::Prog(p));
                    }),
                    flag,
                    cancellable,
                );
                let _ = tx.send(Msg::Done(res));
            })
            .ok();

        let this = self.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            loop {
                match rx.try_recv() {
                    Ok(Msg::Prog(p)) => {
                        if !this.closed.get() {
                            this.progress.set_fraction(p.progress.clamp(0.0, 1.0));
                            this.progress.set_text(Some(&p.message));
                            this.speed_message.set_label(&p.message);
                        }
                    }
                    Ok(Msg::Done(res)) => {
                        this.finish_speed(res);
                        return glib::ControlFlow::Break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(_) => return glib::ControlFlow::Break,
                }
            }
        });
    }

    fn finish_speed(&self, res: SpeedResult) {
        *self.speed_cancel.borrow_mut() = None;
        if self.closed.get() {
            return;
        }
        self.start_button.set_sensitive(true);
        self.cancel_button.set_sensitive(false);
        let res_json = json!({
            "status": res.status,
            "partial": res.partial,
            "error": res.error,
            "download_mbps": res.download_mbps,
            "upload_mbps": res.upload_mbps,
            "latency_ms": res.latency_ms,
            "jitter_ms": res.jitter_ms,
            "latency_samples_ms": res.latency_samples_ms,
            "download_bytes": res.download_bytes,
            "upload_bytes": res.upload_bytes,
            "upload_confirmed_bytes": res.upload_confirmed_bytes,
            "duration_s": res.duration_s,
            "server": res.server,
            "server_colo": res.server_colo,
            "url": res.url,
            "completed_at": res.completed_at,
            "method": "single_connection_https_payload_including_ack",
        });
        *self.speed_result.borrow_mut() = Some(res_json.clone());

        let complete = res.status == "complete";
        self.progress.set_fraction(if complete { 1.0 } else { 0.0 });
        self.progress.set_text(Some(if complete {
            "測定完了"
        } else if res.status == "cancelled" {
            "中止しました"
        } else {
            "測定できませんでした"
        }));

        for (k, v) in [
            ("download_mbps", res.download_mbps),
            ("upload_mbps", res.upload_mbps),
            ("latency_ms", res.latency_ms),
            ("jitter_ms", res.jitter_ms),
        ] {
            let unit = if k.ends_with("_ms") { "ms" } else { "Mbps" };
            let txt = v.map_or_else(|| "—".into(), |n| format!("{n:.1} {unit}"));
            self.speed_values[k].set_label(&txt);
        }

        let mut detail = format!(
            "受信 {} / 送信 {}",
            bytes_text(Some(res.download_bytes as u64)),
            bytes_text(Some(res.upload_bytes as u64))
        );
        if complete {
            let colo = res.server_colo.as_deref().unwrap_or(&res.server);
            detail.push_str(&format!(" · {colo} · {}", format_ts(res.completed_at)));
            let mut history = self.read_history();
            history.insert(0, res_json);
            history.truncate(12);
            if let Err(e) = atomic_json(&self.history_path, &Value::Array(history)) {
                detail.push_str(&format!(" · 履歴保存に失敗: {e}"));
            } else {
                self.update_speed_history();
            }
        } else {
            let msg = res
                .error
                .as_deref()
                .unwrap_or("測定を中止しました。表示できる値は完了した測定項目のみです。");
            detail.push_str(&format!(" · {msg}"));
        }
        self.speed_message.set_label(&detail);
    }

    fn read_history(&self) -> Vec<Value> {
        let Ok(meta) = fs::metadata(&self.history_path) else {
            return Vec::new();
        };
        if meta.len() > 100_000 {
            return Vec::new();
        }
        let Ok(text) = fs::read_to_string(&self.history_path) else {
            return Vec::new();
        };
        let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&text) else {
            return Vec::new();
        };
        arr.into_iter()
            .filter(|item| {
                item["status"].as_str() == Some("complete")
                    && ["download_mbps", "upload_mbps", "completed_at"]
                        .iter()
                        .all(|k| item[*k].as_f64().is_some_and(|n| n.is_finite() && n >= 0.0))
            })
            .take(12)
            .collect()
    }

    fn update_speed_history(&self) {
        clear_box(&self.speed_history);
        let history = self.read_history();
        if history.is_empty() {
            self.speed_history.append(&make_label(
                "測定履歴はまだありません。",
                "sm-caption sm-list-row",
                false,
                false,
                false,
            ));
            return;
        }
        for item in history {
            let ts = format_ts(item["completed_at"].as_f64());
            let dl = item["download_mbps"].as_f64().unwrap_or(0.0);
            let ul = item["upload_mbps"].as_f64().unwrap_or(0.0);
            let row = make_box(false, 10, "sm-list-row");
            let ts_lbl = make_label(&ts, "sm-caption", false, false, true);
            ts_lbl.set_hexpand(true);
            row.append(&ts_lbl);
            row.append(&make_label(&format!("↓ {dl:.1} Mbps"), "sm-detail semibold sm-legend-rx", false, false, false));
            row.append(&make_label(&format!("↑ {ul:.1} Mbps"), "sm-detail semibold sm-legend-tx", false, false, false));
            self.speed_history.append(&row);
        }
    }

    fn export(self: &Rc<Self>) {
        let snap = self.snapshot.borrow();
        if snap.is_null() {
            return;
        }
        let data = json!({
            "application": APP_ID,
            "snapshot": *snap,
            "speed_test": *self.speed_result.borrow(),
            "limitations": "観測範囲内の情報。安全性・暗号化の保証ではありません。接続先IPとプロセス情報を含みます。",
        });
        drop(snap);

        let chooser = gtk::FileDialog::builder()
            .title("観測結果を保存（接続先IP・プロセス情報を含みます）")
            .initial_name(&format!("network-security-{}.json", Local::now().format("%Y%m%d-%H%M%S")))
            .build();
        let root_win = self.widget.root().and_then(|r| r.downcast::<gtk::Window>().ok());
        let this = self.clone();
        chooser.save(root_win.as_ref(), None::<&gio::Cancellable>, move |res| {
            let Ok(file) = res else {
                return;
            };
            let Some(path) = file.path() else {
                this.live_label.set_label("保存失敗: ローカルの保存先を選択してください。");
                return;
            };
            match atomic_json(&path, &data) {
                Ok(()) => this.live_label.set_label("観測結果を保存しました"),
                Err(e) => this.live_label.set_label(&format!("保存失敗: {e}")),
            }
        });
    }

    pub fn close(&self) {
        self.closed.set(true);
        if let Some(id) = self.timer_id.borrow_mut().take() {
            id.remove();
        }
        if let Some((ref flag, ref canc)) = *self.speed_cancel.borrow() {
            flag.store(true, Ordering::Release);
            canc.cancel();
        }
    }
}
