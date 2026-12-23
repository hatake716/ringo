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
use crate::metrics::{processor_name, Monitor, StorageMetrics, SystemSample};
use crate::quota::{format_percent, read_quotas, QuotaResult};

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
        .width_request(28)
        .height_request(28)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    badge.add_css_class("sm-icon-badge");
    badge.add_css_class(tone);
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(16);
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
        let name = make_label(title_text, "sm-detail semibold", false, false, false);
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
        titles.append(&make_label("ストレージ", "sm-card-title", false, false, false));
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

pub struct ActivityPage {
    pub widget: gtk::ScrolledWindow,
    cpu: HardwareCard,
    mem_total: gtk::Label,
    mem_used: gtk::Label,
    mem_available: gtk::Label,
    mem_meter: gtk::ProgressBar,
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
    stamp: gtk::Label,
    busy: Cell<bool>,
}

impl ActivityPage {
    pub fn new() -> Rc<Self> {
        let (widget, content) = page(
            "アクティビティ",
            "CPU・メモリ・グラフィックス・ローカル推論・ストレージの使用状況",
        );
        let cpu = HardwareCard::new("CPU", false);
        cpu.identity.set_label(&processor_name());

        let memory = make_box(true, 11, "sm-card");
        memory.set_hexpand(true);
        let mem_hdr = make_box(false, 10, "");
        mem_hdr.set_valign(gtk::Align::Center);
        mem_hdr.append(&make_icon_badge("drive-harddisk-solidstate-symbolic", "teal"));
        let mem_titles = make_box(true, 1, "");
        mem_titles.set_hexpand(true);
        mem_titles.append(&make_label("メモリ (RAM)", "sm-card-title", false, false, false));
        let mem_total = make_label("物理メモリ", "sm-caption", true, false, false);
        mem_titles.append(&mem_total);
        mem_hdr.append(&mem_titles);
        memory.append(&mem_hdr);
        let mem_row = gtk::Box::builder().spacing(16).homogeneous(true).build();
        let mem_used = metric_pair(&mem_row, "使用中");
        let mem_available = metric_pair(&mem_row, "利用可能");
        memory.append(&mem_row);
        let mem_meter = make_track("ram");
        memory.append(&mem_meter);

        let processors = gtk::Box::builder().spacing(12).homogeneous(true).build();
        processors.append(&cpu.root);
        processors.append(&memory);
        content.append(&processors);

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

        Rc::new(Self {
            widget,
            cpu,
            mem_total,
            mem_used,
            mem_available,
            mem_meter,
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
            stamp,
            busy: Cell::new(false),
        })
    }

    pub fn refresh(self: &Rc<Self>) {
        self.refresh_cloud();
        if self.busy.get() {
            return;
        }
        self.busy.set(true);
        let mon = self.monitor.clone();
        let this = self.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Option<SystemSample>>();
        std::thread::Builder::new()
            .name("system-metrics".into())
            .spawn(move || {
                let sample = mon.lock().ok().map(|mut m| m.sample());
                let _ = tx.send(sample);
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

    fn display(&self, sample: Option<SystemSample>) {
        self.busy.set(false);
        let Some(s) = sample else {
            self.stamp
                .set_label("更新に失敗しました。表示は前回の観測値です。");
            return;
        };
        self.cpu.update_cpu(s.cpu.usage, s.cpu.temperature);
        self.mem_used.set_label(&format_capacity(s.memory.used));
        self.mem_available
            .set_label(&format_capacity(s.memory.available));
        let mem_pct = match (s.memory.used, s.memory.total) {
            (Some(u), Some(t)) if t > 0 => Some((u as f64) * 100.0 / (t as f64)),
            _ => None,
        };
        let mut tot_txt = format!("総容量  {}", format_capacity(s.memory.total));
        if let Some(p) = mem_pct {
            tot_txt.push_str(&format!("   ·   {p:.1}% 使用中"));
        }
        self.mem_total.set_label(&tot_txt);
        set_track(&self.mem_meter, mem_pct);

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

        self.stamp.set_label(&format!(
            "最終更新  {}     毎秒更新",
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
        for name in ["ChatGPT", "Claude", "Antigravity"] {
            let card = make_box(true, 10, "sm-card");
            let hdr = make_box(false, 8, "");
            hdr.set_valign(gtk::Align::Center);
            let title = make_label(name, "sm-card-title", false, false, false);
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
                    bar.set_size_request(45, -1);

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
