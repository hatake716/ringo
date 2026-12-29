//! Activity & AI Quota dashboard pages matching `dashboard.py`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use app_common::{make_box, make_label};
use chrono::Local;

use crate::cloud_storage::{DriveSample, GoogleDriveStorage};
use crate::htop_core::{
    format_bytes_compact, format_uptime, HtopSnapshot, ProcessCollector,
};
use crate::htop_view::ProcessManagerView;
use crate::htop_widgets::{
    BarSegment, CpuCoresCanvas, HistorySample, HtopPalette, ResourceHistoryGraph, StackedBarCanvas,
};
use crate::metrics::{processor_name, Monitor, StorageMetrics, SystemSample};
use crate::quota::{format_percent, read_quotas, QuotaResult};
use crate::scale::{scaled_i32, scaled_spacing, LayoutState};

pub fn page(title: &str, description: &str) -> (gtk::ScrolledWindow, gtk::Box) {
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let clamp = adw::Clamp::builder()
        .maximum_size(960)
        .tightening_threshold(600)
        .build();
    let content = make_box(true, 16, "sm-page");
    clamp.set_child(Some(&content));
    scroll.set_child(Some(&clamp));
    let heading = make_box(true, 4, "");
    heading.append(&make_label(title, "sm-page-title", true, false, false));
    heading.append(&make_label(description, "sm-page-subtitle", true, false, false));
    content.append(&heading);
    (scroll, content)
}

pub fn make_icon_badge(icon_name: &str, tone: &str) -> gtk::Box {
    let badge = gtk::Box::builder()
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    badge.add_css_class("sm-icon-badge");
    badge.add_css_class(tone);
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_hexpand(true);
    img.set_vexpand(true);
    img.set_halign(gtk::Align::Center);
    img.set_valign(gtk::Align::Center);
    badge.append(&img);
    badge
}

fn format_num(val: Option<f64>, unit: &str, digits: usize) -> String {
    match val {
        None => "—".to_string(),
        Some(v) => format!("{:.*} {unit}", digits, v),
    }
}

pub fn format_capacity(val: Option<u64>) -> String {
    let Some(v) = val else {
        return "—".to_string();
    };
    const UNITS: &[(&str, f64, usize)] = &[
        ("TiB", (1u64 << 40) as f64, 2),
        ("GiB", (1u64 << 30) as f64, 1),
        ("MiB", (1u64 << 20) as f64, 1),
        ("KiB", (1u64 << 10) as f64, 1),
    ];
    let vf = v as f64;
    for &(unit, size, digits) in UNITS {
        if vf >= size {
            return format!("{:.*} {unit}", digits, vf / size);
        }
    }
    format!("{v} B")
}

fn metric_pair(parent: &gtk::Box, name: &str) -> gtk::Label {
    let group = make_box(true, 2, "");
    group.set_hexpand(true);
    group.append(&make_label(name, "sm-caption", false, false, false));
    let val = make_label("—", "sm-metric-value", false, false, false);
    group.append(&val);
    parent.append(&group);
    val
}

fn make_track(css_class: &str) -> gtk::ProgressBar {
    let bar = gtk::ProgressBar::new();
    bar.add_css_class("sm-meter");
    bar.add_css_class(css_class);
    bar
}

fn set_track(bar: &gtk::ProgressBar, percent: Option<f64>) {
    bar.set_visible(percent.is_some());
    if let Some(p) = percent {
        bar.set_fraction((p / 100.0).clamp(0.0, 1.0));
    }
}

struct HardwareCard {
    root: gtk::Box,
    title: gtk::Label,
    identity: gtk::Label,
    usage: gtk::Label,
    temp: gtk::Label,
    bar: gtk::ProgressBar,
    memory: Option<gtk::Label>,
}

impl HardwareCard {
    fn new(title_text: &str, gpu: bool) -> Self {
        let root = make_box(true, 11, "sm-card");
        root.set_hexpand(true);
        let hdr = make_box(false, 10, "");
        hdr.set_valign(gtk::Align::Center);
        let badge = if gpu {
            make_icon_badge("video-display-symbolic", "indigo")
        } else {
            make_icon_badge("computer-symbolic", "accent")
        };
        hdr.append(&badge);
        let titles = make_box(true, 1, "");
        titles.set_hexpand(true);
        let title = make_label(title_text, "sm-card-title", true, false, false);
        let identity = make_label("", "sm-caption", true, false, false);
        titles.append(&title);
        titles.append(&identity);
        hdr.append(&titles);
        root.append(&hdr);
        let row = gtk::Box::builder()
            .spacing(16)
            .homogeneous(true)
            .build();
        let usage = metric_pair(&row, "使用率");
        let temp = metric_pair(&row, "温度");
        root.append(&row);
        let bar = make_track(if gpu { "gpu" } else { "cpu" });
        root.append(&bar);
        let memory = if gpu {
            let l = make_label("", "sm-detail", true, false, false);
            root.append(&l);
            Some(l)
        } else {
            None
        };
        Self {
            root,
            title,
            identity,
            usage,
            temp,
            bar,
            memory,
        }
    }

    fn update_cpu(&self, usage: Option<f64>, temperature: Option<f64>) {
        self.usage.set_label(&format_num(usage, "%", 1));
        self.temp.set_label(&format_num(temperature, "°C", 1));
        set_track(&self.bar, usage);
    }

    fn update_gpu(&self, gpu: &crate::metrics::GpuMetrics) {
        self.usage.set_label(&format_num(gpu.usage, "%", 1));
        self.temp.set_label(&format_num(gpu.temperature, "°C", 1));
        set_track(&self.bar, gpu.usage);
        let mut driver = gpu
            .driver
            .clone()
            .unwrap_or_else(|| "ドライバー未割当".to_string());
        if gpu.suspended {
            driver.push_str(" · スリープ中（省電力）");
        } else if matches!(driver.as_str(), "vfio-pci" | "pci-stub") {
            driver.push_str(" · ホストから計測不可");
        }
        self.identity.set_label(&format!("{}   ·   {driver}", gpu.pci));
        if let Some(ref mem_lbl) = self.memory {
            let gib = (1u64 << 30) as f64;
            if gpu.vram_used.is_some() || gpu.vram_total.is_some() {
                let mut vram = match gpu.vram_used {
                    None => "—".to_string(),
                    Some(u) => format!("{:.2} GiB", (u as f64) / gib),
                };
                if let Some(tot) = gpu.vram_total {
                    vram.push_str(&format!(" / {:.1} GiB", (tot as f64) / gib));
                }
                let prefix = if gpu.vram_is_shared { "共有 VRAM" } else { "VRAM" };
                mem_lbl.set_label(&format!("{prefix}    {vram}"));
            } else if gpu.vram_is_shared {
                mem_lbl.set_label("VRAM    共有メモリ（システム RAM）");
            } else {
                mem_lbl.set_label("VRAM    —");
            }
        }
    }
}

struct StorageRow {
    root: gtk::Box,
    usage: gtk::Label,
    meter: gtk::ProgressBar,
    info: gtk::Label,
}

impl StorageRow {
    fn new(title_text: &str) -> Self {
        let root = make_box(true, 5, "sm-storage-row");
        let header = make_box(false, 8, "");
        let name = make_label(title_text, "sm-detail semibold", false, false, true);
        name.set_hexpand(true);
        let usage = make_label("", "sm-detail", false, false, false);
        header.append(&name);
        header.append(&usage);
        root.append(&header);
        let meter = make_track("disk");
        root.append(&meter);
        let info = make_label("", "sm-caption", true, false, false);
        root.append(&info);
        Self {
            root,
            usage,
            meter,
            info,
        }
    }

    fn update(&self, used: Option<u64>, total: Option<u64>, available: Option<u64>, description: &str) {
        self.usage.set_label(&format!("{} / {}", format_capacity(used), format_capacity(total)));
        let pct = match (used, total) {
            (Some(u), Some(t)) if t > 0 => Some((u as f64) * 100.0 / (t as f64)),
            _ => None,
        };
        set_track(&self.meter, pct);
        let mut parts = Vec::new();
        if !description.is_empty() {
            parts.push(description.to_string());
        }
        if let Some(av) = available {
            parts.push(format!("利用可能 {}", format_capacity(Some(av))));
        }
        self.info.set_label(&parts.join("   ·   "));
    }
}

struct StorageSection {
    widget: gtk::Box,
    local: gtk::Box,
    rows: RefCell<BTreeMap<String, StorageRow>>,
    cloud: StorageRow,
    busy: Cell<bool>,
    next_poll: Cell<Option<Instant>>,
}

impl StorageSection {
    fn new() -> Self {
        let widget = make_box(true, 10, "sm-card");
        let hdr = make_box(false, 10, "");
        hdr.set_valign(gtk::Align::Center);
        hdr.append(&make_icon_badge("drive-harddisk-symbolic", "blue"));
        let titles = make_box(true, 1, "");
        titles.set_hexpand(true);
        titles.append(&make_label("ストレージ", "sm-card-title", true, false, false));
        titles.append(&make_label(
            "使用量 / 総容量。ローカルは5秒ごと、Google Drive は5分ごとに確認します。",
            "sm-caption",
            true,
            false,
            false,
        ));
        hdr.append(&titles);
        widget.append(&hdr);
        let local = make_box(true, 0, "");
        widget.append(&local);
        let cloud = StorageRow::new("Google Drive（アカウント容量）");
        cloud.root.set_visible(false);
        widget.append(&cloud.root);
        Self {
            widget,
            local,
            rows: RefCell::new(BTreeMap::new()),
            cloud,
            busy: Cell::new(false),
            next_poll: Cell::new(None),
        }
    }

    fn update_local(&self, devices: &[StorageMetrics]) {
        let mut rows = self.rows.borrow_mut();
        let mounts: HashSet<&str> = devices.iter().map(|d| d.mount.as_str()).collect();
        let gone: Vec<String> = rows
            .keys()
            .filter(|k| !mounts.contains(k.as_str()))
            .cloned()
            .collect();
        for m in gone {
            if let Some(r) = rows.remove(&m) {
                self.local.remove(&r.root);
            }
        }
        for dev in devices {
            if !rows.contains_key(&dev.mount) {
                let title = match dev.mount.as_str() {
                    "/" => "システム".to_string(),
                    "/boot/efi" | "/efi" => "EFI 起動領域".to_string(),
                    "/boot" => {
                        if dev.filesystem == "vfat" {
                            "EFI 起動領域".to_string()
                        } else {
                            "起動領域".to_string()
                        }
                    }
                    "/home" => "ホーム".to_string(),
                    "/nix" | "/nix/store" => "Nix ストア".to_string(),
                    "/mnt/steam" => "Steam".to_string(),
                    "/mnt/backup" => "バックアップ".to_string(),
                    "/tmp" => "一時領域".to_string(),
                    other => Path::new(other)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| other.to_string()),
                };
                let r = StorageRow::new(&title);
                self.local.append(&r.root);
                rows.insert(dev.mount.clone(), r);
            }
            let row = &rows[&dev.mount];
            let mut desc = format!("{}   ·   {}  ({})", dev.mount, dev.device, dev.filesystem);
            if Path::new(&dev.device)
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("zram"))
            {
                desc.push_str("   ·   RAM ディスク");
            }
            row.update(dev.used, dev.total, dev.available, &desc);
        }
    }
}

struct CombinedSample {
    sys: SystemSample,
    htop: HtopSnapshot,
}

fn make_legend_dot(css_class: &str, text: &str) -> gtk::Box {
    let bx = make_box(false, 4, "");
    bx.set_valign(gtk::Align::Center);
    let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    dot.add_css_class("sm-legend-dot");
    dot.add_css_class(css_class);
    dot.set_valign(gtk::Align::Center);
    bx.append(&dot);
    bx.append(&make_label(text, "sm-caption", false, false, false));
    bx
}

const INTERVAL_OPTIONS: &[(&str, u64)] = &[
    ("0.5秒", 500),
    ("1秒", 1000),
    ("2秒", 2000),
    ("5秒", 5000),
];

pub struct ActivityPage {
    pub widget: gtk::Box,
    pub toolbar: gtk::Box,
    inner_stack: gtk::Stack,
    pause_btn: gtk::ToggleButton,
    paused: Cell<bool>,
    interval_ms: Cell<u64>,
    next_sample: Cell<Option<Instant>>,

    // Responsive layout containers
    ov_content: gtk::Box,
    summary_wrap: adw::WrapBox,
    processors: gtk::Box,
    hist_hdr: gtk::Box,
    hist_legend: adw::WrapBox,
    cpu_legend: adw::WrapBox,
    mem_legend: adw::WrapBox,
    last_layout: Cell<LayoutState>,
    last_top_procs: RefCell<Vec<(i32, String, f64, u64)>>,

    // Summary strip
    sum_uptime: gtk::Label,
    sum_load: gtk::Label,
    sum_tasks: gtk::Label,

    // Overview cards
    cpu: HardwareCard,
    cpu_freq: gtk::Label,
    cpu_cores: CpuCoresCanvas,
    mem_total: gtk::Label,
    mem_used: gtk::Label,
    mem_available: gtk::Label,
    mem_stack_bar: StackedBarCanvas,
    mem_breakdown_lbl: gtk::Label,
    swap_lbl: gtk::Label,
    swap_stack_bar: StackedBarCanvas,
    history_graph: ResourceHistoryGraph,
    top_procs_box: gtk::Box,

    gpu_box: gtk::FlowBox,
    gpu_cards: RefCell<BTreeMap<String, HardwareCard>>,
    no_gpu: gtk::Label,
    llm_card: gtk::Box,
    llm_state: gtk::Label,
    prompt: gtk::Label,
    decode: gtk::Label,
    storage: Rc<StorageSection>,
    drive_reader: std::sync::Arc<std::sync::Mutex<GoogleDriveStorage>>,
    monitor: std::sync::Arc<std::sync::Mutex<Monitor>>,
    collector: std::sync::Arc<std::sync::Mutex<ProcessCollector>>,
    proc_view: Rc<ProcessManagerView>,
    stamp: gtk::Label,
    busy: Cell<bool>,
}

impl ActivityPage {
    pub fn new(window: adw::ApplicationWindow, overlay: adw::ToastOverlay) -> Rc<Self> {
        let widget = make_box(true, 0, "");
        widget.set_vexpand(true);
        widget.set_hexpand(true);

        let inner_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .vexpand(true)
            .hexpand(true)
            .build();
        widget.append(&inner_stack);

        // Header toolbar: segmented Overview/Processes switcher + Pause + Interval selector
        let toolbar = make_box(false, 8, "");
        toolbar.set_valign(gtk::Align::Center);
        let switcher = gtk::StackSwitcher::builder()
            .stack(&inner_stack)
            .valign(gtk::Align::Center)
            .build();
        switcher.add_css_class("sm-segmented");
        toolbar.append(&switcher);

        let pause_btn = gtk::ToggleButton::builder()
            .icon_name("media-playback-pause-symbolic")
            .tooltip_text("更新を一時停止 (Space)")
            .build();
        pause_btn.add_css_class("flat");
        pause_btn.add_css_class("sm-toolbar-btn");
        toolbar.append(&pause_btn);

        let interval_labels: Vec<&str> = INTERVAL_OPTIONS.iter().map(|&(l, _)| l).collect();
        let interval_dd = gtk::DropDown::from_strings(&interval_labels);
        interval_dd.set_selected(1); // 1秒
        interval_dd.set_tooltip_text(Some("更新間隔"));
        interval_dd.add_css_class("sm-interval-drop");
        toolbar.append(&interval_dd);

        // --- Overview tab ---
        let (ov_scroll, content) = page(
            "アクティビティ",
            "CPU・メモリ・プロセス・グラフィックス・ローカル推論・ストレージの総合監視",
        );

        // System summary strip
        let summary_strip = make_box(true, 0, "sm-card sm-summary-strip");
        let summary_wrap = adw::WrapBox::new();
        summary_wrap.set_child_spacing(20);
        summary_wrap.set_line_spacing(8);
        let make_stat = |label: &str| -> gtk::Label {
            let bx = make_box(true, 1, "");
            bx.set_hexpand(true);
            bx.append(&make_label(label, "sm-caption", true, false, false));
            let val = make_label("—", "sm-detail semibold sm-mono", true, false, false);
            bx.append(&val);
            summary_wrap.append(&bx);
            val
        };
        let sum_uptime = make_stat("稼働時間");
        let sum_load = make_stat("ロードアベレージ (1 / 5 / 15m)");
        let sum_tasks = make_stat("タスク / スレッド");
        summary_strip.append(&summary_wrap);
        content.append(&summary_strip);

        // CPU card (upgraded with per-core stacked bars)
        let cpu = HardwareCard::new("CPU", false);
        cpu.identity.set_label(&processor_name());
        cpu.bar.set_visible(false);
        let cpu_freq = make_label("", "sm-caption sm-mono", true, false, false);
        cpu.root.append(&cpu_freq);
        let cpu_cores = CpuCoresCanvas::new(false);
        cpu.root.append(&cpu_cores.widget);
        let cpu_legend = adw::WrapBox::new();
        cpu_legend.set_child_spacing(10);
        cpu_legend.set_line_spacing(4);
        cpu_legend.append(&make_legend_dot("user", "ユーザー"));
        cpu_legend.append(&make_legend_dot("sys", "システム"));
        cpu_legend.append(&make_legend_dot("nice", "Nice"));
        cpu_legend.append(&make_legend_dot("io", "I/O待機"));
        cpu_legend.append(&make_legend_dot("irq", "IRQ"));
        cpu.root.append(&cpu_legend);

        // Memory & Swap card (upgraded with stacked bars)
        let memory = make_box(true, 10, "sm-card");
        memory.set_hexpand(true);
        let mem_hdr = make_box(false, 10, "");
        mem_hdr.set_valign(gtk::Align::Center);
        mem_hdr.append(&make_icon_badge("drive-harddisk-solidstate-symbolic", "teal"));
        let mem_titles = make_box(true, 1, "");
        mem_titles.set_hexpand(true);
        mem_titles.append(&make_label("メモリ (RAM) / スワップ", "sm-card-title", true, false, false));
        let mem_total = make_label("物理メモリ", "sm-caption", true, false, false);
        mem_titles.append(&mem_total);
        mem_hdr.append(&mem_titles);
        memory.append(&mem_hdr);
        let mem_row = gtk::Box::builder().spacing(16).homogeneous(true).build();
        let mem_used = metric_pair(&mem_row, "使用中");
        let mem_available = metric_pair(&mem_row, "利用可能");
        memory.append(&mem_row);
        let mem_stack_bar = StackedBarCanvas::new(10);
        memory.append(&mem_stack_bar.widget);
        let mem_legend = adw::WrapBox::new();
        mem_legend.set_child_spacing(10);
        mem_legend.set_line_spacing(4);
        mem_legend.append(&make_legend_dot("mem-used", "使用中"));
        mem_legend.append(&make_legend_dot("mem-buf", "バッファ"));
        mem_legend.append(&make_legend_dot("mem-shared", "共有"));
        mem_legend.append(&make_legend_dot("mem-cache", "キャッシュ"));
        memory.append(&mem_legend);
        let mem_breakdown_lbl = make_label("", "sm-caption sm-mono", true, false, false);
        memory.append(&mem_breakdown_lbl);

        let swap_hdr = make_box(false, 8, "");
        swap_hdr.append(&make_label("スワップ", "sm-caption", false, false, false));
        let swap_lbl = make_label("—", "sm-caption sm-mono", false, false, true);
        swap_lbl.set_hexpand(true);
        swap_lbl.set_xalign(1.0);
        swap_hdr.append(&swap_lbl);
        memory.append(&swap_hdr);
        let swap_stack_bar = StackedBarCanvas::new(8);
        memory.append(&swap_stack_bar.widget);

        let processors = gtk::Box::builder().spacing(12).homogeneous(true).build();
        processors.append(&cpu.root);
        processors.append(&memory);
        content.append(&processors);

        // 120-sample CPU / Memory / Swap History Graph
        let hist_card = make_box(true, 10, "sm-card");
        let hist_hdr = make_box(false, 10, "");
        let hist_title = make_label("CPU・メモリ履歴", "sm-card-title", true, false, false);
        hist_title.set_hexpand(true);
        hist_hdr.append(&hist_title);
        let hist_legend = adw::WrapBox::new();
        hist_legend.set_child_spacing(10);
        hist_legend.set_line_spacing(4);
        hist_legend.append(&make_legend_dot("user", "CPU合計"));
        hist_legend.append(&make_legend_dot("sys", "CPUシステム"));
        hist_legend.append(&make_legend_dot("mem-used", "メモリ"));
        hist_legend.append(&make_legend_dot("io", "スワップ"));
        hist_hdr.append(&hist_legend);
        hist_card.append(&hist_hdr);
        let history_graph = ResourceHistoryGraph::new();
        let hist_frame = make_box(true, 0, "sm-plot-frame");
        hist_frame.append(&history_graph.widget);
        hist_card.append(&hist_frame);
        content.append(&hist_card);

        // Top 5 processes preview card
        let top_card = make_box(true, 10, "sm-card");
        let top_hdr = make_box(false, 10, "");
        top_hdr.set_valign(gtk::Align::Center);
        top_hdr.append(&make_icon_badge("utilities-system-monitor-symbolic", "green"));
        let top_titles = make_box(true, 1, "");
        top_titles.set_hexpand(true);
        top_titles.append(&make_label("負荷の高いプロセス (Top 5)", "sm-card-title", true, false, false));
        top_titles.append(&make_label("CPU 使用率順 · クリックで詳細プロセス管理を開きます", "sm-caption", true, false, false));
        top_hdr.append(&top_titles);
        let open_procs_btn = gtk::Button::with_label("すべて表示 →");
        open_procs_btn.add_css_class("sm-link-btn");
        top_hdr.append(&open_procs_btn);
        top_card.append(&top_hdr);
        let top_procs_box = make_box(true, 0, "sm-top-procs");
        top_card.append(&top_procs_box);
        content.append(&top_card);

        let gpu_box = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(2)
            .homogeneous(true)
            .row_spacing(12)
            .column_spacing(12)
            .valign(gtk::Align::Start)
            .hexpand(true)
            .build();
        content.append(&gpu_box);
        let no_gpu = make_label("グラフィックスを確認中…", "sm-muted", true, false, false);
        content.append(&no_gpu);

        let llm = make_box(true, 11, "sm-card");
        let llm_hdr = make_box(false, 10, "");
        llm_hdr.set_valign(gtk::Align::Center);
        llm_hdr.append(&make_icon_badge("system-run-symbolic", "accent"));
        let llm_titles = make_box(true, 1, "");
        llm_titles.set_hexpand(true);
        llm_titles.append(&make_label("ローカル LLM", "sm-card-title", false, false, false));
        let llm_state = make_label("Strata に接続中…", "sm-caption", true, false, false);
        llm_titles.append(&llm_state);
        llm_hdr.append(&llm_titles);
        llm.append(&llm_hdr);
        let llm_row = gtk::Box::builder().spacing(16).homogeneous(true).build();
        let prompt = metric_pair(&llm_row, "入力処理");
        let decode = metric_pair(&llm_row, "トークン生成");
        llm.append(&llm_row);
        llm.append(&make_label(
            "OpenCode の接続先である Strata が計測。同じエンジンを使うリクエストを含みます。",
            "sm-caption",
            true,
            false,
            false,
        ));
        content.append(&llm);

        let storage = Rc::new(StorageSection::new());
        content.append(&storage.widget);
        let stamp = make_label("初回の計測を待っています", "sm-caption", true, false, false);
        content.append(&stamp);

        inner_stack.add_titled(&ov_scroll, Some("overview"), "概要");

        // --- Processes tab (full interactive htop view) ---
        let collector_inst = ProcessCollector::new();
        let current_uid = collector_inst.current_uid();
        let proc_view = ProcessManagerView::new(window, overlay, current_uid);
        inner_stack.add_titled(&proc_view.widget, Some("processes"), "プロセス");

        let this = Rc::new(Self {
            widget,
            toolbar,
            inner_stack: inner_stack.clone(),
            pause_btn: pause_btn.clone(),
            paused: Cell::new(false),
            interval_ms: Cell::new(1000),
            next_sample: Cell::new(None),
            ov_content: content,
            summary_wrap,
            processors,
            hist_hdr,
            hist_legend,
            cpu_legend,
            mem_legend,
            last_layout: Cell::new(LayoutState::default()),
            last_top_procs: RefCell::new(Vec::new()),
            sum_uptime,
            sum_load,
            sum_tasks,
            cpu,
            cpu_freq,
            cpu_cores,
            mem_total,
            mem_used,
            mem_available,
            mem_stack_bar,
            mem_breakdown_lbl,
            swap_lbl,
            swap_stack_bar,
            history_graph,
            top_procs_box,
            gpu_box,
            gpu_cards: RefCell::new(BTreeMap::new()),
            no_gpu,
            llm_card: llm,
            llm_state,
            prompt,
            decode,
            storage,
            drive_reader: std::sync::Arc::new(std::sync::Mutex::new(GoogleDriveStorage::new())),
            monitor: std::sync::Arc::new(std::sync::Mutex::new(Monitor::default())),
            collector: std::sync::Arc::new(std::sync::Mutex::new(collector_inst)),
            proc_view: proc_view.clone(),
            stamp,
            busy: Cell::new(false),
        });

        {
            let st = inner_stack;
            open_procs_btn.connect_clicked(move |_| st.set_visible_child_name("processes"));
        }
        {
            let t = this.clone();
            pause_btn.connect_toggled(move |b| {
                let p = b.is_active();
                t.paused.set(p);
                b.set_icon_name(if p {
                    "media-playback-start-symbolic"
                } else {
                    "media-playback-pause-symbolic"
                });
                b.set_tooltip_text(Some(if p {
                    "更新を再開 (Space)"
                } else {
                    "更新を一時停止 (Space)"
                }));
                if !p {
                    t.refresh();
                }
            });
        }
        {
            let t = this.clone();
            interval_dd.connect_selected_notify(move |dd| {
                let idx = dd.selected() as usize;
                let ms = INTERVAL_OPTIONS.get(idx).map_or(1000, |&(_, m)| m);
                t.interval_ms.set(ms);
                t.next_sample
                    .set(Some(Instant::now() + Duration::from_millis(ms)));
            });
        }
        {
            let pb = this.pause_btn.clone();
            let t_ref = this.clone();
            proc_view.set_callbacks(
                Rc::new(move || pb.set_active(!pb.is_active())),
                Rc::new(move || t_ref.refresh()),
            );
        }

        this
    }

    pub fn apply_layout(&self, state: LayoutState) {
        self.last_layout.set(state);
        self.toolbar
            .set_spacing(scaled_spacing(8, state.scale, 4));
        self.ov_content
            .set_spacing(scaled_spacing(16, state.scale, 8));

        let wrap_x = scaled_spacing(20, state.scale, 10);
        let wrap_y = scaled_spacing(8, state.scale, 4);
        self.summary_wrap.set_child_spacing(wrap_x);
        self.summary_wrap.set_line_spacing(wrap_y);

        let leg_x = scaled_spacing(10, state.scale, 6);
        self.cpu_legend.set_child_spacing(leg_x);
        self.mem_legend.set_child_spacing(leg_x);
        self.hist_legend.set_child_spacing(leg_x);

        let stacked_proc = state.content_width < 700;
        self.processors.set_orientation(if stacked_proc {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        self.processors.set_homogeneous(!stacked_proc);
        self.processors
            .set_spacing(scaled_spacing(12, state.scale, 7));

        let stacked_hist = state.content_width < 580;
        self.hist_hdr.set_orientation(if stacked_hist {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        self.hist_hdr
            .set_spacing(scaled_spacing(10, state.scale, 6));

        self.gpu_box
            .set_max_children_per_line(if state.content_width < 660 { 1 } else { 2 });
        let gpu_gap = scaled_spacing(12, state.scale, 7) as u32;
        self.gpu_box.set_row_spacing(gpu_gap);
        self.gpu_box.set_column_spacing(gpu_gap);

        self.cpu_cores.set_scale(state.scale);
        self.mem_stack_bar.set_scale(state.scale);
        self.swap_stack_bar.set_scale(state.scale);
        self.history_graph.set_scale(state.scale);

        if !self.last_top_procs.borrow().is_empty() {
            self.render_top_procs();
        }
        self.proc_view.apply_layout(state);
    }

    fn render_top_procs(&self) {
        while let Some(child) = self.top_procs_box.first_child() {
            self.top_procs_box.remove(&child);
        }
        let st = self.last_layout.get();
        let row_gap = scaled_spacing(10, st.scale, 5);
        let pid_w = scaled_i32(54, st.scale, 42);
        let bar_w = scaled_i32(52, st.scale, 34);
        let cpu_w = scaled_i32(50, st.scale, 40);
        let mem_w = scaled_i32(54, st.scale, 42);
        let show_pid = st.content_width >= 400;
        let show_bar = st.content_width >= 470;

        for (pid, comm, cpu_percent, rss_bytes) in self.last_top_procs.borrow().iter() {
            let row = make_box(false, row_gap, "sm-top-proc-row");
            row.set_valign(gtk::Align::Center);
            let pid_l = make_label(&pid.to_string(), "sm-caption sm-mono", false, false, false);
            pid_l.set_width_request(pid_w);
            pid_l.set_xalign(1.0);
            pid_l.set_visible(show_pid);
            let name_l = make_label(comm, "sm-detail semibold", false, false, true);
            name_l.set_hexpand(true);
            let bar = gtk::ProgressBar::new();
            bar.add_css_class("sm-mini-bar");
            bar.set_width_request(bar_w);
            bar.set_valign(gtk::Align::Center);
            bar.set_fraction((*cpu_percent / 100.0).clamp(0.0, 1.0));
            if *cpu_percent >= 80.0 {
                bar.add_css_class("hot");
            } else if *cpu_percent >= 35.0 {
                bar.add_css_class("warm");
            }
            bar.set_visible(show_bar);
            let cpu_l = make_label(&format!("{cpu_percent:.1}%"), "sm-detail sm-mono", false, false, false);
            cpu_l.set_width_request(cpu_w);
            cpu_l.set_xalign(1.0);
            let mem_l = make_label(&format_bytes_compact(*rss_bytes), "sm-caption sm-mono", false, false, false);
            mem_l.set_width_request(mem_w);
            mem_l.set_xalign(1.0);
            row.append(&pid_l);
            row.append(&name_l);
            row.append(&bar);
            row.append(&cpu_l);
            row.append(&mem_l);
            self.top_procs_box.append(&row);
        }
    }

    pub fn tick(self: &Rc<Self>) {
        if self.paused.get() {
            return;
        }
        if self
            .next_sample
            .get()
            .is_some_and(|due| Instant::now() < due)
        {
            return;
        }
        self.refresh();
    }

    pub fn refresh(self: &Rc<Self>) {
        self.refresh_cloud();
        if self.busy.get() {
            return;
        }
        self.busy.set(true);
        self.next_sample
            .set(Some(Instant::now() + Duration::from_millis(self.interval_ms.get())));
        let mon = self.monitor.clone();
        let col = self.collector.clone();
        let want_threads = self.proc_view.include_user_threads();
        let this = self.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Option<CombinedSample>>();
        std::thread::Builder::new()
            .name("system-metrics".into())
            .spawn(move || {
                let sys = mon.lock().ok().map(|mut m| m.sample());
                let htop = col.lock().ok().map(|mut c| c.sample(want_threads));
                let combined = match (sys, htop) {
                    (Some(sys), Some(htop)) => Some(CombinedSample { sys, htop }),
                    _ => None,
                };
                let _ = tx.send(combined);
            })
            .ok();

        glib::timeout_add_local(Duration::from_millis(25), move || {
            match rx.try_recv() {
                Ok(sample) => {
                    this.display(sample);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    this.display(None);
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn refresh_cloud(self: &Rc<Self>) {
        if self.storage.busy.get()
            || self
                .storage
                .next_poll
                .get()
                .is_some_and(|t| Instant::now() < t)
        {
            return;
        }
        self.storage.busy.set(true);
        let reader = self.drive_reader.clone();
        let this = self.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Option<DriveSample>>();
        std::thread::Builder::new()
            .name("drive-capacity".into())
            .spawn(move || {
                let res = reader.lock().ok().and_then(|mut r| r.sample());
                let _ = tx.send(res);
            })
            .ok();

        glib::timeout_add_local(Duration::from_millis(50), move || {
            match rx.try_recv() {
                Ok(row) => {
                    this.storage.busy.set(false);
                    this.storage
                        .next_poll
                        .set(Some(Instant::now() + Duration::from_secs(30)));
                    this.storage.cloud.root.set_visible(row.is_some());
                    if let Some(ref r) = row {
                        let mut info = r.status.clone();
                        if let Some(du) = r.drive_used {
                            info.push_str(&format!("   ·   Drive 内 {}", format_capacity(Some(du))));
                        }
                        this.storage.cloud.update(r.used, r.total, r.free, &info);
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    this.storage.busy.set(false);
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn display(&self, sample: Option<CombinedSample>) {
        self.busy.set(false);
        let Some(combined) = sample else {
            self.stamp
                .set_label("更新に失敗しました。表示は前回の観測値です。");
            return;
        };
        let s = combined.sys;
        let h = combined.htop;
        let pal = HtopPalette::current();

        // Update System Summary Strip
        self.sum_uptime.set_label(&format_uptime(h.summary.uptime_secs));
        self.sum_load.set_label(&format!(
            "{:.2}   {:.2}   {:.2}",
            h.summary.load_1, h.summary.load_5, h.summary.load_15
        ));
        self.sum_tasks.set_label(&format!(
            "{} プロセス · {} スレッド · {} 実行中",
            h.summary.total_processes, h.summary.user_threads, h.summary.running_processes
        ));

        // Update CPU card + per-core bars (keep card headline synchronized)
        let agg_usage = if h.cpu.cores.is_empty() {
            s.cpu.usage
        } else {
            Some(h.cpu.aggregate.active_pct)
        };
        self.cpu.update_cpu(agg_usage, s.cpu.temperature);
        self.cpu.bar.set_visible(false);
        if let Some(mhz) = h.cpu.aggregate.freq_mhz {
            self.cpu_freq.set_label(&format!(
                "{} コア   ·   平均 {:.2} GHz   ·   User {:.1}%  Sys {:.1}%  I/O {:.1}%",
                h.num_cpus,
                mhz as f64 / 1000.0,
                h.cpu.aggregate.user_pct,
                h.cpu.aggregate.system_pct,
                h.cpu.aggregate.iowait_pct
            ));
        } else {
            self.cpu_freq.set_label(&format!(
                "{} コア   ·   User {:.1}%  Sys {:.1}%  I/O {:.1}%",
                h.num_cpus,
                h.cpu.aggregate.user_pct,
                h.cpu.aggregate.system_pct,
                h.cpu.aggregate.iowait_pct
            ));
        }
        self.cpu_cores.set_data(&h.cpu);

        // Update Memory & Swap stacked bars
        self.mem_used.set_label(&format_capacity(Some(h.memory.used)));
        self.mem_available
            .set_label(&format_capacity(Some(h.memory.available)));
        let mem_pct = if h.memory.total > 0 {
            Some((h.memory.used as f64) * 100.0 / (h.memory.total as f64))
        } else {
            None
        };
        let mut tot_txt = format!("総容量  {}", format_capacity(Some(h.memory.total)));
        if let Some(p) = mem_pct {
            tot_txt.push_str(&format!("   ·   {p:.1}% 使用中"));
        }
        self.mem_total.set_label(&tot_txt);
        if h.memory.total > 0 {
            let tf = h.memory.total as f64;
            self.mem_stack_bar.set_segments(vec![
                BarSegment { frac: h.memory.anon_used as f64 / tf, rgb: pal.mem_used },
                BarSegment { frac: h.memory.buffers as f64 / tf, rgb: pal.mem_buf },
                BarSegment { frac: h.memory.shared as f64 / tf, rgb: pal.mem_shared },
                BarSegment { frac: h.memory.cache as f64 / tf, rgb: pal.mem_cache },
            ]);
            self.mem_breakdown_lbl.set_label(&format!(
                "匿名 {}  ·  Buf {}  ·  Shm {}  ·  Cache {}",
                format_bytes_compact(h.memory.anon_used),
                format_bytes_compact(h.memory.buffers),
                format_bytes_compact(h.memory.shared),
                format_bytes_compact(h.memory.cache)
            ));
        }

        let swap_pct = if h.memory.swap_total > 0 {
            let sf = h.memory.swap_total as f64;
            self.swap_stack_bar.set_segments(vec![
                BarSegment { frac: h.memory.swap_used as f64 / sf, rgb: pal.swap_used },
                BarSegment { frac: h.memory.swap_cached as f64 / sf, rgb: pal.swap_cached },
            ]);
            let pct = (h.memory.swap_used as f64) * 100.0 / sf;
            self.swap_lbl.set_label(&format!(
                "{} / {}  ({pct:.1}%)",
                format_bytes_compact(h.memory.swap_used),
                format_bytes_compact(h.memory.swap_total)
            ));
            pct
        } else {
            self.swap_stack_bar.set_segments(Vec::new());
            self.swap_lbl.set_label("無効");
            0.0
        };

        // Push to rolling history graph
        self.history_graph.push(HistorySample {
            cpu_total: h.cpu.aggregate.active_pct,
            cpu_system: h.cpu.aggregate.system_pct,
            mem_pct: mem_pct.unwrap_or(0.0),
            swap_pct,
        });

        // Update Top 5 processes preview
        let mut top: Vec<&crate::htop_core::ProcessInfo> = h
            .processes
            .iter()
            .filter(|p| !p.is_kernel && !p.is_thread)
            .collect();
        top.sort_by(|a, b| {
            b.cpu_percent
                .partial_cmp(&a.cpu_percent)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
        });
        {
            let mut stored = self.last_top_procs.borrow_mut();
            stored.clear();
            for p in top.into_iter().take(5) {
                stored.push((p.pid, p.comm.clone(), p.cpu_percent, p.rss_bytes));
            }
        }
        self.render_top_procs();

        // Update full interactive process view
        self.proc_view.update(&h);

        self.storage.update_local(&s.storage);

        let mut gcards = self.gpu_cards.borrow_mut();
        let active_pcis: HashSet<&str> = s.gpus.iter().map(|g| g.pci.as_str()).collect();
        let gone: Vec<String> = gcards
            .keys()
            .filter(|k| !active_pcis.contains(k.as_str()))
            .cloned()
            .collect();
        for pci in gone {
            if let Some(card) = gcards.remove(&pci) {
                if let Some(parent) = card.root.parent() {
                    self.gpu_box.remove(&parent);
                } else {
                    self.gpu_box.remove(&card.root);
                }
            }
        }
        for (idx, gpu) in s.gpus.iter().enumerate() {
            if !gcards.contains_key(&gpu.pci) {
                let c = HardwareCard::new(&gpu.name, true);
                self.gpu_box.append(&c.root);
                gcards.insert(gpu.pci.clone(), c);
            }
            let c = &gcards[&gpu.pci];
            c.title.set_label(&format!("GPU {}  ·  {}", idx + 1, gpu.name));
            c.update_gpu(gpu);
        }
        self.gpu_box.set_visible(!s.gpus.is_empty());
        self.no_gpu.set_visible(s.gpus.is_empty());
        self.no_gpu
            .set_label("グラフィックスデバイスが見つかりません");

        self.llm_card.set_visible(s.llm.configured);
        if s.llm.configured {
            let mut llm_parts = Vec::new();
            if let Some(ref m) = s.llm.model {
                llm_parts.push(m.as_str());
            }
            llm_parts.push(s.llm.status.as_str());
            self.llm_state.set_label(&llm_parts.join("  ·  "));
            self.prompt.set_label(&format_num(s.llm.input_tps, "tok/s", 1));
            self.decode.set_label(&format_num(s.llm.output_tps, "tok/s", 1));
        }

        let int_sec = (self.interval_ms.get() as f64) / 1000.0;
        let _ = self.inner_stack.visible_child_name();
        self.stamp.set_label(&format!(
            "最終更新  {}     {int_sec:.1}秒ごと更新",
            Local::now().format("%H:%M:%S")
        ));
    }
}

struct QuotaWidgets {
    detail: gtk::Label,
    meters: gtk::Grid,
    link: gtk::LinkButton,
}

pub struct QuotasPage {
    pub widget: gtk::ScrolledWindow,
    content: gtk::Box,
    cards: Vec<gtk::Box>,
    grids: Vec<gtk::Grid>,
    rows: BTreeMap<&'static str, QuotaWidgets>,
    stamp: gtk::Label,
    reload: gtk::Button,
    next_refresh: Cell<Option<Instant>>,
    busy: Cell<bool>,
}

impl QuotasPage {
    pub fn new() -> Rc<Self> {
        let (widget, content) = page(
            "AI サービスの利用枠",
            "この PC でログインしているアカウントの残り使用量",
        );
        let mut rows = BTreeMap::new();
        let mut cards = Vec::new();
        let mut grids = Vec::new();
        for name in ["ChatGPT", "Claude", "Antigravity"] {
            let card = make_box(true, 10, "sm-card");
            let hdr = make_box(false, 8, "");
            hdr.set_valign(gtk::Align::Center);
            let title = make_label(name, "sm-card-title", true, false, false);
            title.set_hexpand(true);
            hdr.append(&title);
            let link = gtk::LinkButton::builder()
                .label("サービスで確認")
                .halign(gtk::Align::End)
                .valign(gtk::Align::Center)
                .visible(false)
                .build();
            link.add_css_class("sm-link-btn");
            hdr.append(&link);
            card.append(&hdr);
            let meters = gtk::Grid::builder().row_spacing(10).column_spacing(12).build();
            let detail = make_label("利用状況を確認中…", "sm-muted", true, true, false);
            card.append(&meters);
            card.append(&detail);
            cards.push(card.clone());
            grids.push(meters.clone());
            rows.insert(name, QuotaWidgets { detail, meters, link });
            content.append(&card);
        }

        let stamp = make_label("サービスに問い合わせています", "sm-caption", true, false, false);
        stamp.set_hexpand(true);
        let footer = make_box(false, 8, "");
        footer.append(&stamp);
        let reload = gtk::Button::with_label("今すぐ更新");
        footer.append(&reload);
        content.append(&footer);

        let this = Rc::new(Self {
            widget,
            content,
            cards,
            grids,
            rows,
            stamp,
            reload: reload.clone(),
            next_refresh: Cell::new(None),
            busy: Cell::new(false),
        });

        let t2 = this.clone();
        reload.connect_clicked(move |_| t2.refresh(true));
        this
    }

    pub fn apply_layout(&self, state: LayoutState) {
        self.content
            .set_spacing(scaled_spacing(16, state.scale, 8));
        let card_sp = scaled_spacing(10, state.scale, 6);
        for card in &self.cards {
            card.set_spacing(card_sp);
        }
        let col_sp = scaled_spacing(12, state.scale, 6) as u32;
        let row_sp = scaled_spacing(10, state.scale, 6) as u32;
        for grid in &self.grids {
            grid.set_column_spacing(col_sp);
            grid.set_row_spacing(row_sp);
        }
    }

    pub fn refresh(self: &Rc<Self>, force: bool) {
        if self.busy.get()
            || (!force && self.next_refresh.get().is_some_and(|t| Instant::now() < t))
        {
            return;
        }
        self.busy.set(true);
        self.reload.set_sensitive(false);
        self.stamp.set_label("サービスに問い合わせています…");

        let (tx, rx) = std::sync::mpsc::channel::<Vec<QuotaResult>>();
        std::thread::Builder::new()
            .name("service-quotas".into())
            .spawn(move || {
                let _ = tx.send(read_quotas());
            })
            .ok();

        let this = self.clone();
        glib::timeout_add_local(Duration::from_millis(80), move || {
            match rx.try_recv() {
                Ok(res) => {
                    this.display(res);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    this.display(Vec::new());
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn display(&self, results: Vec<QuotaResult>) {
        self.busy.set(false);
        self.reload.set_sensitive(true);
        self.next_refresh
            .set(Some(Instant::now() + Duration::from_secs(300)));

        for (&name, widgets) in &self.rows {
            let item = results.iter().find(|r| r.name == name);
            let detail_txt = item
                .and_then(|r| r.source.as_deref().or(Some(r.detail.as_str())))
                .unwrap_or("利用状況を取得できませんでした。");
            widgets.detail.set_label(detail_txt);
            while let Some(child) = widgets.meters.first_child() {
                widgets.meters.remove(&child);
            }
            if let Some(r) = item {
                for (i, w) in r.windows.iter().enumerate() {
                    let row_idx = i as i32;
                    let bar = make_track("quota");
                    bar.set_tooltip_text(Some(&format!("{}   {:.1}%", w.label, w.remaining_percent)));
                    bar.update_property(&[gtk::accessible::Property::Label(&w.label)]);
                    set_track(&bar, Some(w.remaining_percent));
                    bar.set_hexpand(true);
                    bar.set_valign(gtk::Align::Center);
                    bar.set_size_request(36, -1);

                    let name_and_reset = make_box(true, 1, "");
                    name_and_reset.append(&make_label(&w.label, "sm-detail", true, false, false));
                    if let Some(ref res) = w.reset {
                        name_and_reset.append(&make_label(
                            &format!("{res} リセット"),
                            "sm-caption",
                            true,
                            false,
                            false,
                        ));
                    }
                    widgets.meters.attach(&name_and_reset, 0, row_idx, 1, 1);
                    widgets.meters.attach(&bar, 1, row_idx, 1, 1);
                    let pct_lbl = make_label(
                        &format!("残り {}%", format_percent(w.remaining_percent)),
                        "sm-detail semibold",
                        false,
                        false,
                        false,
                    );
                    pct_lbl.set_xalign(1.0);
                    widgets.meters.attach(&pct_lbl, 2, row_idx, 1, 1);
                }
                widgets.link.set_visible(!r.url.is_empty());
                if !r.url.is_empty() {
                    widgets.link.set_uri(r.url);
                }
            } else {
                widgets.link.set_visible(false);
            }
        }
        self.stamp.set_label(&format!(
            "最終照会  {}     5分ごとに確認",
            Local::now().format("%H:%M:%S")
        ));
    }
}
