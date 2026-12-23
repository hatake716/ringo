//! Android ミラーリングの GTK4 / libadwaita ウィンドウ (`ui.py` 互換)。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;

use crate::adb::{Adb, DeviceTracker, ManualConnection, WirelessPairing};
use crate::core::{self, APP_NAME};

pub const STYLE_CSS: &str = include_str!("style.css");

fn label_w(text: &str, classes: &[&str], wrap: bool, xalign: f32, max_chars: i32) -> gtk::Label {
    let w = gtk::Label::new(Some(text));
    w.set_xalign(xalign);
    if wrap {
        w.set_wrap(true);
        w.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
        w.set_justify(if (xalign - 0.5).abs() < 0.01 {
            gtk::Justification::Center
        } else {
            gtk::Justification::Left
        });
    }
    if max_chars > 0 {
        w.set_max_width_chars(max_chars);
    }
    for &c in classes {
        w.add_css_class(c);
    }
    w
}

fn sized_box(css_class: &str, width: i32, height: i32, vertical: bool) -> gtk::Box {
    let bx = gtk::Box::new(
        if vertical {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        },
        0,
    );
    bx.add_css_class(css_class);
    bx.set_size_request(width, height);
    bx
}

pub fn phone_outline(css_class: &str, width: i32, height: i32, screen: &str) -> gtk::Box {
    let phone = sized_box(css_class, width, height, true);
    phone.add_css_class("phone-outline");
    phone.set_overflow(gtk::Overflow::Hidden);

    let camera = sized_box("punch-hole", 5, 5, false);
    camera.set_halign(gtk::Align::Center);
    camera.set_margin_top((height / 26).max(4));
    phone.append(&camera);

    if screen == "on" {
        let sp = (width / 12).max(3);
        let grid = gtk::Grid::builder()
            .column_spacing(sp)
            .row_spacing(sp)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .vexpand(true)
            .build();
        let cell = (width / 6).max(6);
        for index in 0..12 {
            let cls = format!("app-dot-{}", index % 6);
            let dot = sized_box(&cls, cell, cell, false);
            dot.add_css_class("app-dot");
            grid.attach(&dot, index % 3, index / 3, 1, 1);
        }
        phone.append(&grid);
    } else if screen == "off" {
        let lock = gtk::Image::from_icon_name("system-lock-screen-symbolic");
        lock.set_pixel_size((width / 4).max(12));
        lock.set_vexpand(true);
        lock.set_valign(gtk::Align::Center);
        lock.add_css_class("screen-off-lock");
        phone.append(&lock);
    }
    phone.set_vexpand(false);
    phone
}

fn welcome_illustration() -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(22)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::End)
        .build();

    let computer = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::End)
        .build();
    let screen = sized_box("illus-display", 240, 150, true);
    let mirror = phone_outline("illus-mirror", 50, 104, "on");
    mirror.set_halign(gtk::Align::Center);
    mirror.set_valign(gtk::Align::Center);
    mirror.set_vexpand(true);
    screen.append(&mirror);
    computer.append(&screen);

    let stand = sized_box("illus-stand", 56, 14, false);
    stand.set_halign(gtk::Align::Center);
    computer.append(&stand);

    let base = sized_box("illus-base", 104, 5, false);
    base.set_halign(gtk::Align::Center);
    computer.append(&base);
    row.append(&computer);

    let phone = phone_outline("illus-phone", 72, 148, "off");
    phone.set_valign(gtk::Align::End);
    row.append(&phone);
    row
}

pub struct QrCodeView {
    pub widget: gtk::DrawingArea,
    matrix: Rc<RefCell<Vec<Vec<bool>>>>,
}

impl QrCodeView {
    pub fn new(size: i32) -> Self {
        let matrix: Rc<RefCell<Vec<Vec<bool>>>> = Rc::new(RefCell::new(Vec::new()));
        let mat_c = matrix.clone();
        let da = gtk::DrawingArea::builder()
            .content_width(size)
            .content_height(size)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        da.update_property(&[gtk::accessible::Property::Label("ペアリング用の QR コード")]);
        da.set_draw_func(move |_area, cr, width, height| {
            let m = mat_c.borrow();
            let count = m.len() as i32;
            if count == 0 {
                return;
            }
            let module = (width.min(height) / count).max(1);
            let drawn = module * count;
            let left = (width - drawn) / 2;
            let top = (height - drawn) / 2;
            cr.set_source_rgb(0.0, 0.0, 0.0);
            for (y, row) in m.iter().enumerate() {
                let mut x = 0usize;
                let cnt = count as usize;
                while x < cnt {
                    if !row[x] {
                        x += 1;
                        continue;
                    }
                    let start = x;
                    while x < cnt && row[x] {
                        x += 1;
                    }
                    cr.rectangle(
                        (left + (start as i32) * module) as f64,
                        (top + (y as i32) * module) as f64,
                        ((x - start) as i32 * module) as f64,
                        module as f64,
                    );
                }
            }
            let _ = cr.fill();
        });
        Self { widget: da, matrix }
    }

    pub fn set_text(&self, text: &str) {
        *self.matrix.borrow_mut() = core::qr_matrix(text);
        self.widget.queue_draw();
    }
}

pub struct StatusRow {
    pub widget: gtk::Box,
    spinner: adw::Spinner,
    icon: gtk::Image,
    text: gtk::Label,
}

impl StatusRow {
    pub fn new() -> Self {
        let bx = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        bx.add_css_class("status-row");
        let spinner = adw::Spinner::new();
        spinner.set_size_request(16, 16);
        let icon = gtk::Image::new();
        icon.set_pixel_size(16);
        let text = label_w("", &["status-text"], true, 0.0, 0);
        text.set_hexpand(true);
        bx.append(&spinner);
        bx.append(&icon);
        bx.append(&text);
        Self {
            widget: bx,
            spinner,
            icon,
            text,
        }
    }

    pub fn set_status(&self, kind: &str, message: &str) {
        for old in ["success", "error", "problem"] {
            self.widget.remove_css_class(old);
        }
        if matches!(kind, "success" | "error" | "problem") {
            self.widget.add_css_class(kind);
        }
        let busy = matches!(kind, "waiting" | "pairing" | "connecting");
        self.spinner.set_visible(busy);
        self.icon.set_visible(!busy);
        let icon_name = match kind {
            "success" => "object-select-symbolic",
            "error" => "dialog-error-symbolic",
            "problem" => "dialog-warning-symbolic",
            _ => "dialog-information-symbolic",
        };
        self.icon.set_icon_name(Some(icon_name));
        self.text.set_label(message);
    }
}

fn steps_box(items: &[&str]) -> gtk::Box {
    let bx = gtk::Box::new(gtk::Orientation::Vertical, 12);
    for (idx, text) in items.iter().enumerate() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let badge = label_w(&(idx + 1).to_string(), &["step-number"], false, 0.5, 0);
        badge.set_valign(gtk::Align::Start);
        badge.set_size_request(22, 22);
        row.append(&badge);
        let body = label_w(text, &["step-text"], true, 0.0, 0);
        body.set_hexpand(true);
        row.append(&body);
        bx.append(&row);
    }
    bx
}

fn page_box(spacing: i32) -> gtk::Box {
    let p = gtk::Box::new(gtk::Orientation::Vertical, spacing);
    p.set_margin_start(40);
    p.set_margin_end(40);
    p.set_margin_top(6);
    p.set_margin_bottom(28);
    p
}

// --- OnboardingWindow -------------------------------------------------------

pub struct OnboardingWindow {
    pub window: adw::ApplicationWindow,
    adb: Adb,
    tracker: Rc<DeviceTracker>,
    pub intent: RefCell<String>,
    pub remembered_endpoint: RefCell<String>,
    pub succeeded: Cell<bool>,
    done: Cell<bool>,
    last_endpoint: String,
    history: RefCell<Vec<String>>,
    pairing: RefCell<Option<Rc<WirelessPairing>>>,
    manual: RefCell<Option<Rc<ManualConnection>>>,
    tracker_handler: Cell<u64>,
    finish_source: RefCell<Option<glib::SourceId>>,

    back_button: gtk::Button,
    stack: gtk::Stack,
    continue_button: gtk::Button,
    usb_status: StatusRow,
    qr_view: QrCodeView,
    qr_status: StatusRow,
    retry_button: gtk::Button,
    manual_host: gtk::Entry,
    manual_port: gtk::Entry,
    manual_pair_port: gtk::Entry,
    manual_code: gtk::Entry,
    manual_button: gtk::Button,
    manual_status: StatusRow,

    on_connected: Rc<dyn Fn(&Rc<OnboardingWindow>, &str)>,
    on_destroyed: Rc<dyn Fn(&Rc<OnboardingWindow>)>,
}

impl OnboardingWindow {
    pub fn new(
        app: &adw::Application,
        adb: Adb,
        tracker: Rc<DeviceTracker>,
        intent: &str,
        problem: Option<&str>,
        last_endpoint: &str,
        on_connected: impl Fn(&Rc<OnboardingWindow>, &str) + 'static,
        on_destroyed: impl Fn(&Rc<OnboardingWindow>) + 'static,
    ) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(APP_NAME)
            .default_width(520)
            .default_height(680)
            .resizable(false)
            .build();
        window.add_css_class("android-mirroring-window");
        window.add_css_class("onboarding-window");

        let toolbar = adw::ToolbarView::new();
        toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
        let header = adw::HeaderBar::builder().show_title(false).build();
        header.add_css_class("unified-header");
        let back_button = gtk::Button::from_icon_name("go-previous-symbolic");
        back_button.set_tooltip_text(Some("戻る"));
        back_button.add_css_class("flat");
        header.pack_start(&back_button);
        toolbar.add_top_bar(&header);

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideLeftRight)
            .transition_duration(260)
            .vexpand(true)
            .build();
        toolbar.set_content(Some(&stack));
        window.set_content(Some(&toolbar));

        // Welcome
        let w_page = page_box(0);
        let illus = welcome_illustration();
        illus.set_margin_top(10);
        illus.set_margin_bottom(26);
        w_page.append(&illus);
        w_page.append(&label_w(APP_NAME, &["onboarding-title"], false, 0.5, 0));
        let body = label_w(
            "このコンピュータから Android スマートフォンを使えます。\n\
             本体は画面を消したまま、離れた場所に置いておけます。",
            &["onboarding-body"],
            true,
            0.5,
            40,
        );
        body.set_margin_top(10);
        w_page.append(&body);

        let features = gtk::Box::new(gtk::Orientation::Vertical, 14);
        features.set_margin_top(24);
        features.set_halign(gtk::Align::Center);
        for (icon_n, title, desc) in [
            ("view-app-grid-symbolic", "アプリをそのまま", "スマートフォンのアプリを、キーボードとマウスで操作できます。"),
            ("preferences-system-notifications-symbolic", "通知とコントロールセンター", "ミラーリング中も、通知やクイック設定をこの画面から開けます。"),
            ("camera-web-symbolic", "連係カメラ", "スマートフォンのカメラを、ビデオ会議の Web カメラとして使えます。"),
        ] {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
            row.add_css_class("feature-row");
            let icon = gtk::Image::from_icon_name(icon_n);
            icon.set_pixel_size(22);
            icon.set_valign(gtk::Align::Start);
            icon.add_css_class("feature-icon");
            row.append(&icon);
            let lbls = gtk::Box::new(gtk::Orientation::Vertical, 2);
            lbls.append(&label_w(title, &["feature-title"], false, 0.0, 0));
            lbls.append(&label_w(desc, &["feature-body"], true, 0.0, 34));
            row.append(&lbls);
            features.append(&row);
        }
        w_page.append(&features);
        let spacer = gtk::Box::builder().vexpand(true).build();
        w_page.append(&spacer);

        let continue_button = gtk::Button::with_label("続ける");
        continue_button.add_css_class("suggested-action");
        continue_button.add_css_class("continue-button");
        continue_button.set_halign(gtk::Align::Center);
        w_page.append(&continue_button);
        let note = label_w("USB ケーブル、同じ Wi-Fi、または Tailscale でつなぎます。", &["onboarding-note"], true, 0.5, 0);
        note.set_margin_top(10);
        w_page.append(&note);
        stack.add_named(&w_page, Some("welcome"));

        // Method page
        let m_page = page_box(0);
        m_page.append(&gtk::Box::builder().vexpand(true).build());
        let hero = phone_outline("hero-phone", 58, 116, "on");
        hero.set_halign(gtk::Align::Center);
        hero.set_margin_bottom(22);
        m_page.append(&hero);
        m_page.append(&label_w("つなぎ方を選んでください", &["page-title"], false, 0.5, 0));
        let m_sub = label_w("どれも Android の「開発者向けオプション」を使います。", &["page-subtitle"], true, 0.5, 0);
        m_sub.set_margin_top(6);
        m_sub.set_margin_bottom(26);
        m_page.append(&m_sub);

        let cards = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let make_card = |icon_n: &str, title: &str, desc: &str| {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 14);
            let icon = gtk::Image::from_icon_name(icon_n);
            icon.set_pixel_size(28);
            icon.add_css_class("method-icon");
            content.append(&icon);
            let lbls = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(3)
                .hexpand(true)
                .valign(gtk::Align::Center)
                .build();
            lbls.append(&label_w(title, &["method-title"], false, 0.0, 0));
            lbls.append(&label_w(desc, &["method-body"], true, 0.0, 0));
            content.append(&lbls);
            let arr = gtk::Image::from_icon_name("go-next-symbolic");
            arr.add_css_class("method-arrow");
            content.append(&arr);
            let b = gtk::Button::builder().child(&content).build();
            b.add_css_class("method-card");
            b
        };
        let usb_btn = make_card("media-removable-symbolic", "USB ケーブルでつなぐ", "いちばん安定していて、遅れも少ない方法です。");
        let qr_btn = make_card("network-wireless-symbolic", "Wi-Fi でペアリング", "「ワイヤレス デバッグ」の QR 読み取りでつなぎます。");
        let man_btn = make_card("network-vpn-symbolic", "Tailscale・IP アドレスで接続", "住所を直接指定して、離れた場所の端末にもつなぎます。");
        cards.append(&usb_btn);
        cards.append(&qr_btn);
        cards.append(&man_btn);
        m_page.append(&cards);
        m_page.append(&gtk::Box::builder().vexpand(true).build());
        stack.add_named(&m_page, Some("method"));

        // USB page
        let u_page = page_box(0);
        u_page.append(&label_w("USB でつなぐ", &["page-title"], false, 0.5, 0));
        let u_illus = gtk::Box::new(gtk::Orientation::Vertical, 0);
        u_illus.set_halign(gtk::Align::Center);
        u_illus.set_margin_top(22);
        let up = phone_outline("hero-phone", 58, 116, "off");
        up.set_halign(gtk::Align::Center);
        u_illus.append(&up);
        let plug = sized_box("usb-plug", 16, 9, false);
        plug.set_halign(gtk::Align::Center);
        u_illus.append(&plug);
        let cable = sized_box("usb-cable", 4, 34, false);
        cable.set_halign(gtk::Align::Center);
        u_illus.append(&cable);
        u_page.append(&u_illus);
        let u_steps = steps_box(&[
            "「設定」→「デバイス情報」の「ビルド番号」を\n7 回タップして、開発者向けオプションを有効にします。",
            "「設定」→「システム」→「開発者向けオプション」で\n「USB デバッグ」をオンにします。",
            "USB ケーブルでこのコンピュータにつなぎ、\nスマートフォンに出る「USB デバッグを許可しますか?」で\n「許可」をタップします。",
        ]);
        u_steps.set_margin_top(22);
        u_page.append(&u_steps);
        u_page.append(&gtk::Box::builder().vexpand(true).build());
        let usb_status = StatusRow::new();
        u_page.append(&usb_status.widget);
        stack.add_named(&u_page, Some("usb"));

        // QR page
        let q_page = page_box(0);
        q_page.append(&label_w("ワイヤレス デバッグでペアリング", &["page-title"], false, 0.5, 0));
        let q_sub = label_w(
            "開発者向けオプションの読み取り画面を使います。\n通常のカメラ／Google レンズでは読み取れません。",
            &["page-subtitle"],
            true,
            0.5,
            0,
        );
        q_sub.set_margin_top(6);
        q_page.append(&q_sub);
        let q_card = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        q_card.set_halign(gtk::Align::Center);
        q_card.add_css_class("qr-card");
        q_card.set_margin_top(14);
        q_card.set_margin_bottom(16);
        let qr_view = QrCodeView::new(196);
        q_card.append(&qr_view.widget);
        q_page.append(&q_card);
        q_page.append(&steps_box(&[
            "スマートフォンを、このコンピュータと同じ Wi-Fi につなぎます。",
            "「設定」→「システム」→「開発者向けオプション」→\n「ワイヤレス デバッグ」をオンにして開きます。\n(Android 11 以降)",
            "「QR コードによるデバイスのペア設定」をタップし、\nこのコードを読み取ります。",
        ]));
        q_page.append(&gtk::Box::builder().vexpand(true).build());
        let q_bot = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let qr_status = StatusRow::new();
        qr_status.widget.set_hexpand(true);
        q_bot.append(&qr_status.widget);
        let retry_button = gtk::Button::with_label("新しいコード");
        retry_button.add_css_class("pill");
        retry_button.add_css_class("retry-button");
        retry_button.set_valign(gtk::Align::Center);
        q_bot.append(&retry_button);
        q_page.append(&q_bot);
        stack.add_named(&q_page, Some("qr"));

        // Manual page
        let man_page = page_box(14);
        man_page.append(&label_w("Tailscale・IP アドレスで接続", &["page-title"], false, 0.5, 0));
        man_page.append(&label_w(
            "この PC とスマートフォンの両方で Tailscale をオンにし、\n\
             スマートフォンの「ワイヤレス デバッグ」をオンのままにします。\n\
             QR 読み取りと Wi-Fi 検出は同じネットワーク内でしか動かないため、\n\
             Tailscale を跨いだ端末はここで IP アドレス・端末名を入力してつなぎます。",
            &["page-subtitle"],
            true,
            0.0,
            0,
        ));
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 8);
        fields.set_margin_top(6);
        let mk_field = |title: &str, ph: &str, digits: bool| {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let lbl = label_w(title, &["method-body"], true, 0.0, 14);
            lbl.set_valign(gtk::Align::Center);
            lbl.set_size_request(150, -1);
            row.append(&lbl);
            let entry = gtk::Entry::new();
            entry.set_placeholder_text(Some(ph));
            entry.set_hexpand(true);
            if digits {
                entry.set_input_purpose(gtk::InputPurpose::Digits);
            }
            row.append(&entry);
            fields.append(&row);
            entry
        };
        let manual_host = mk_field("IP アドレス・端末名", "100.64.x.x または pixel-10a.tailnet-xyz.ts.net", false);
        let manual_port = mk_field("接続用ポート", "「ワイヤレス デバッグ」の「ポート」", true);
        let manual_pair_port = mk_field("ペア設定用ポート (まだの端末だけ)", "空で可", true);
        let manual_code = mk_field("ペアリングコード (6 桁)", "空で可", true);
        manual_code.set_visibility(false);
        man_page.append(&fields);
        man_page.append(&label_w(
            "接続用ポートは「ワイヤレス デバッグ」の「IP アドレスとポート」の末尾の数字です。\n\
             初回のみ「ペア設定用のコードでデバイスをペア設定」を開き、別のポート番号と 6 桁のコードも入力します。\n\
             ワイヤレスデバッグに Wi-Fi 接続が必要な端末では、Wi-Fi につないでください。",
            &["onboarding-note"],
            true,
            0.0,
            0,
        ));
        let manual_button = gtk::Button::with_label("接続");
        manual_button.add_css_class("suggested-action");
        manual_button.set_halign(gtk::Align::Center);
        manual_button.set_margin_top(6);
        man_page.append(&manual_button);
        let manual_status = StatusRow::new();
        man_page.append(&manual_status.widget);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&man_page)
            .build();
        stack.add_named(&scroller, Some("manual"));

        let obj = Rc::new(Self {
            window,
            adb,
            tracker: tracker.clone(),
            intent: RefCell::new(intent.to_string()),
            remembered_endpoint: RefCell::new(String::new()),
            succeeded: Cell::new(false),
            done: Cell::new(false),
            last_endpoint: last_endpoint.to_string(),
            history: RefCell::new(Vec::new()),
            pairing: RefCell::new(None),
            manual: RefCell::new(None),
            tracker_handler: Cell::new(0),
            finish_source: RefCell::new(None),
            back_button,
            stack,
            continue_button,
            usb_status,
            qr_view,
            qr_status,
            retry_button,
            manual_host,
            manual_port,
            manual_pair_port,
            manual_code,
            manual_button,
            manual_status,
            on_connected: Rc::new(on_connected),
            on_destroyed: Rc::new(on_destroyed),
        });

        let o1 = obj.clone();
        obj.back_button.connect_clicked(move |_| o1.go_back());
        let o2 = obj.clone();
        obj.continue_button.connect_clicked(move |_| o2.on_continue());
        let o3 = obj.clone();
        usb_btn.connect_clicked(move |_| o3.show_page("usb", true));
        let o4 = obj.clone();
        qr_btn.connect_clicked(move |_| o4.show_page("qr", true));
        let o5 = obj.clone();
        man_btn.connect_clicked(move |_| o5.show_page("manual", true));
        let o6 = obj.clone();
        obj.retry_button.connect_clicked(move |_| o6.start_pairing());
        let o7 = obj.clone();
        obj.manual_button.connect_clicked(move |_| o7.start_manual());

        let o8 = obj.clone();
        let tid = tracker.connect_changed(move || o8.devices_changed());
        obj.tracker_handler.set(tid);

        let o9 = obj.clone();
        obj.window.connect_close_request(move |_| {
            o9.stop_pairing();
            o9.stop_manual();
            o9.manual_code.set_text("");
            o9.tracker.disconnect(o9.tracker_handler.get());
            if let Some(src) = o9.finish_source.borrow_mut().take() {
                src.remove();
            }
            glib::Propagation::Proceed
        });
        let o10 = obj.clone();
        obj.window.connect_destroy(move |_| (o10.on_destroyed)(&o10));

        if let Some(prob) = problem {
            obj.show_page("usb", false);
            *obj.history.borrow_mut() = vec!["welcome".into(), "method".into()];
            obj.usb_status.set_status("problem", prob);
        } else {
            obj.show_page("welcome", false);
        }

        obj
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn close(&self) {
        self.window.close();
    }

    fn show_page(self: &Rc<Self>, name: &str, remember: bool) {
        let cur = self.stack.visible_child_name().map(|g| g.to_string());
        if remember {
            if let Some(ref c) = cur {
                if c != name {
                    self.history.borrow_mut().push(c.clone());
                }
            }
        }
        if cur.as_deref() == Some("qr") && name != "qr" {
            self.stop_pairing();
        }
        if cur.as_deref() == Some("manual") && name != "manual" {
            self.stop_manual();
            self.manual_code.set_text("");
        }
        self.stack.set_visible_child_name(name);
        self.back_button.set_visible(name != "welcome");
        match name {
            "usb" => self.devices_changed(),
            "qr" => self.start_pairing(),
            "manual" => {
                if !self.last_endpoint.is_empty() && self.manual_host.text().is_empty() {
                    let (h, p) = core::split_endpoint(&self.last_endpoint);
                    if !h.is_empty() {
                        self.manual_host.set_text(&h);
                        self.manual_port.set_text(&p);
                    }
                }
            }
            _ => {}
        }
    }

    fn go_back(self: &Rc<Self>) {
        let target = self
            .history
            .borrow_mut()
            .pop()
            .unwrap_or_else(|| "welcome".into());
        self.show_page(&target, false);
    }

    fn on_continue(self: &Rc<Self>) {
        let devs = self.tracker.devices.borrow().clone().unwrap_or_default();
        if let Some(d) = core::choose_device(&devs, None) {
            self.finish(&d.serial);
            return;
        }
        self.show_page("method", true);
    }

    fn devices_changed(self: &Rc<Self>) {
        if self.done.get() {
            return;
        }
        let page = self.stack.visible_child_name().map(|g| g.to_string());
        if !matches!(page.as_deref(), Some("usb" | "qr")) {
            return;
        }
        let devs = self.tracker.devices.borrow().clone().unwrap_or_default();
        if let Some(d) = core::choose_device(&devs, None) {
            self.finish(&d.serial);
            return;
        }
        if page.as_deref() != Some("usb") {
            return;
        }
        let err = self.tracker.error.borrow().clone();
        if !err.is_empty() {
            self.usb_status
                .set_status("error", &format!("adb を起動できません: {err}"));
            return;
        }
        if let Some(prob) = core::device_problem(&devs) {
            self.usb_status.set_status("problem", &prob);
        } else {
            self.usb_status.set_status("waiting", "スマートフォンを探しています…");
        }
    }

    fn start_pairing(self: &Rc<Self>) {
        self.stop_pairing();
        self.retry_button.set_visible(true);
        let pairing = WirelessPairing::new(self.adb.clone());
        let o1 = self.clone();
        *pairing.on_status.borrow_mut() = Some(Rc::new(move |kind, msg| {
            if !o1.done.get() {
                o1.qr_status.set_status(kind, msg);
                o1.retry_button.set_visible(kind == "waiting" || kind == "error");
            }
        }));
        let o2 = self.clone();
        *pairing.on_connected.borrow_mut() = Some(Rc::new(move |serial| {
            o2.finish(serial);
        }));
        self.qr_view.set_text(&pairing.qr_text);
        pairing.start();
        *self.pairing.borrow_mut() = Some(pairing);
    }

    fn stop_pairing(&self) {
        if let Some(p) = self.pairing.borrow_mut().take() {
            p.cancel();
        }
    }

    fn start_manual(self: &Rc<Self>) {
        self.stop_manual();
        let target = match core::parse_manual_connection(
            &self.manual_host.text(),
            &self.manual_port.text(),
            &self.manual_pair_port.text(),
            &self.manual_code.text(),
        ) {
            Ok(t) => t,
            Err(e) => {
                self.manual_status.set_status("error", &e);
                return;
            }
        };
        self.manual_status.set_status("connecting", "接続しています…");
        self.manual_button.set_sensitive(false);
        let conn = ManualConnection::new(self.adb.clone());
        let o1 = self.clone();
        *conn.on_status.borrow_mut() = Some(Rc::new(move |kind, msg| {
            if !o1.done.get() {
                o1.manual_status.set_status(kind, msg);
                if kind == "error" {
                    o1.manual_button.set_sensitive(true);
                }
            }
        }));
        let o2 = self.clone();
        let ep_saved = target.endpoint();
        *conn.on_connected.borrow_mut() = Some(Rc::new(move |serial| {
            if !o2.done.get() {
                *o2.remembered_endpoint.borrow_mut() = ep_saved.clone();
                o2.finish(serial);
            }
        }));
        conn.start(target);
        *self.manual.borrow_mut() = Some(conn);
    }

    fn stop_manual(&self) {
        if let Some(m) = self.manual.borrow_mut().take() {
            m.cancel();
        }
        self.manual_button.set_sensitive(true);
        self.manual_status.set_status("idle", "");
    }

    fn finish(self: &Rc<Self>, serial: &str) {
        if self.done.get() {
            return;
        }
        self.done.set(true);
        self.manual_code.set_text("");
        self.stop_pairing();
        self.stop_manual();
        let page = self.stack.visible_child_name().map(|g| g.to_string());
        match page.as_deref() {
            Some("qr") => self.qr_status.set_status("success", "接続しました"),
            Some("manual") => self.manual_status.set_status("success", "接続しました"),
            _ => self.usb_status.set_status("success", "接続しました"),
        }
        self.continue_button.set_sensitive(false);
        let this = self.clone();
        let ser = serial.to_string();
        let src = glib::timeout_add_local_once(Duration::from_millis(500), move || {
            *this.finish_source.borrow_mut() = None;
            if this.window.is_realized() {
                (this.on_connected)(&this, &ser);
            }
        });
        *self.finish_source.borrow_mut() = Some(src);
    }
}

// --- ConnectingWindow -------------------------------------------------------

pub struct ConnectingWindow {
    pub window: adw::ApplicationWindow,
    status_label: gtk::Label,
    closing_by_app: Cell<bool>,
}

impl ConnectingWindow {
    pub fn new(
        app: &adw::Application,
        device_name: &str,
        flex: bool,
        detail: Option<&str>,
        on_cancel: impl Fn() + 'static,
        on_destroyed: impl Fn(&adw::ApplicationWindow) + 'static,
    ) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(APP_NAME)
            .default_width(320)
            .default_height(500)
            .resizable(false)
            .build();
        window.add_css_class("android-mirroring-window");
        window.add_css_class("connecting-window");

        let toolbar = adw::ToolbarView::new();
        toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
        let header = adw::HeaderBar::builder().show_title(false).build();
        header.add_css_class("unified-header");
        toolbar.add_top_bar(&header);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.set_margin_start(28);
        content.set_margin_end(28);
        content.set_margin_bottom(28);

        let frame = gtk::Overlay::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .vexpand(true)
            .build();
        frame.set_child(Some(&phone_outline("device-frame", 124, 252, "blank")));
        let spinner = adw::Spinner::new();
        spinner.set_size_request(32, 32);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_valign(gtk::Align::Center);
        frame.add_overlay(&spinner);
        content.append(&frame);

        let title = label_w(&format!("{device_name} に接続しています…"), &["connecting-title"], true, 0.5, 0);
        title.set_margin_top(22);
        content.append(&title);

        let det_text = detail.unwrap_or_else(|| {
            if flex {
                "サイズ可変の画面を用意しています。\n窓の形に合わせて画面が伸び縮みします。"
            } else if core::TURN_SCREEN_OFF {
                "ミラーリング中、スマートフォンの画面は\n消えたままになります。"
            } else {
                ""
            }
        });
        if !det_text.is_empty() {
            let sub = label_w(det_text, &["connecting-body"], true, 0.5, 30);
            sub.set_margin_top(6);
            content.append(&sub);
        }

        let cancel_btn = gtk::Button::with_label("キャンセル");
        cancel_btn.add_css_class("pill");
        cancel_btn.add_css_class("cancel-button");
        cancel_btn.set_halign(gtk::Align::Center);
        cancel_btn.set_margin_top(22);
        content.append(&cancel_btn);

        toolbar.set_content(Some(&content));
        window.set_content(Some(&toolbar));

        let obj = Rc::new(Self {
            window: window.clone(),
            status_label: title,
            closing_by_app: Cell::new(false),
        });

        let cb_rc: Rc<dyn Fn()> = Rc::new(on_cancel);
        let o1 = obj.clone();
        let cb1 = cb_rc.clone();
        cancel_btn.connect_clicked(move |_| {
            cb1();
            o1.dismiss();
        });
        let o2 = obj.clone();
        let cb2 = cb_rc;
        window.connect_close_request(move |_| {
            if !o2.closing_by_app.get() {
                o2.closing_by_app.set(true);
                cb2();
            }
            glib::Propagation::Proceed
        });
        let w_c = window.clone();
        window.connect_destroy(move |_| on_destroyed(&w_c));

        obj
    }

    pub fn set_status(&self, text: &str) {
        self.status_label.set_text(text);
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn dismiss(&self) {
        self.closing_by_app.set(true);
        self.window.close();
    }
}
