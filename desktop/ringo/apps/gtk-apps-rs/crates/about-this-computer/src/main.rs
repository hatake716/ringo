//! このコンピュータについて — macOS の「この Mac について」にあたる小さな窓 (Rust 版)。

mod sysinfo;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use app_common::rsvg;
use common_glass as glass;

const APP_ID: &str = "org.nixos.AboutThisComputer";
const APP_NAME: &str = "このコンピュータについて";
const STYLE_CSS: &str = include_str!("style.css");
const COMPUTER_SVG: &[u8] = include_bytes!("computer.svg");
const ILLUSTRATION_WIDTH: i32 = 176;
const ILLUSTRATION_HEIGHT: i32 = 110;

const WINDOW_WIDTH: i32 = 280;
const SIDE_MARGIN: i32 = 18;
const KEY_WIDTH: i32 = 86;
const COLUMN_SPACING: u32 = 10;
const CONTENT_WIDTH: i32 = WINDOW_WIDTH - 2 * SIDE_MARGIN;
const VALUE_WIDTH: i32 = CONTENT_WIDTH - KEY_WIDTH - COLUMN_SPACING as i32;

const STYLE_PRIORITY: u32 = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
const GLASS_PRIORITY: u32 = STYLE_PRIORITY + 1;
const GLASS_SELECTORS: &[&str] = &["window.about-window"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (28, 30, 38);

const LIGHT_ILLUSTRATION_CSS: &str = ".ground-core { stop-opacity: 0.28; }";
const SHELL_VERSION_WAIT_MS: u64 = 250;

fn unbreakable(text: &str) -> String {
    let replaced = text.replace(' ', "\u{00a0}");
    let mut out = String::new();
    for (idx, ch) in replaced.chars().enumerate() {
        if idx > 0 {
            out.push('\u{2060}');
        }
        out.push(ch);
    }
    out
}

pub fn value_markup(value: &str, detail: Option<&str>) -> String {
    let mut markup = glib::markup_escape_text(value).to_string();
    if let Some(d) = detail {
        let escaped_detail = glib::markup_escape_text(&unbreakable(d));
        markup.push_str("\u{2002}<span alpha=\"55%\" size=\"92%\">");
        markup.push_str(&escaped_detail);
        markup.push_str("</span>");
    }
    markup
}

fn is_wide_char(ch: char) -> bool {
    let c = ch as u32;
    matches!(
        c,
        0x1100..=0x115F
            | 0x2E80..=0x9FFF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x3FFFF
    )
}

pub fn display_width(text: &str) -> usize {
    text.chars().map(|c| if is_wide_char(c) { 2 } else { 1 }).sum()
}

pub fn summary_rows(summary: &sysinfo::Summary) -> Vec<(String, String, Option<String>)> {
    let mut rows = Vec::new();
    if let Some(ref cpu) = summary.cpu {
        rows.push(("チップ".to_string(), cpu.model.clone(), Some(cpu.detail())));
    }
    for (index, (name, detail)) in summary.gpus.iter().enumerate() {
        rows.push((
            if index == 0 {
                "グラフィックス".to_string()
            } else {
                String::new()
            },
            name.clone(),
            detail.clone(),
        ));
    }
    if let Some(ref mem) = summary.memory {
        rows.push(("メモリ".to_string(), mem.value(), mem.detail()));
    }
    if let Some((ref total, ref avail)) = summary.disk {
        rows.push((
            "起動ディスク".to_string(),
            total.clone(),
            Some(avail.clone()),
        ));
    }
    if let Some((ref os_name, ref os_build)) = summary.os {
        rows.push(("OS".to_string(), os_name.clone(), os_build.clone()));
    }
    if let Some(ref kernel) = summary.kernel {
        rows.push(("カーネル".to_string(), kernel.clone(), None));
    }
    rows
}

pub fn summary_text(
    summary: &sysinfo::Summary,
    desktop: Option<&(String, Option<String>)>,
) -> String {
    let mut lines = Vec::new();
    if let Some(ref name) = summary.computer_name {
        lines.push(name.clone());
    }
    if let Some(ref model) = summary.machine_model {
        lines.push(model.clone());
    }
    let mut rows = summary_rows(summary);
    if let Some((desk_val, desk_det)) = desktop {
        let pos = rows
            .iter()
            .position(|(k, _, _)| k == "カーネル")
            .unwrap_or(rows.len());
        rows.insert(
            pos,
            (
                "デスクトップ".to_string(),
                desk_val.clone(),
                desk_det.clone(),
            ),
        );
    }
    let width = rows
        .iter()
        .map(|(k, _, _)| display_width(k))
        .max()
        .unwrap_or(0);
    for (key, value, detail) in rows {
        let pad = " ".repeat(width.saturating_sub(display_width(&key)));
        let mut line = format!("{pad}{key}  {value}");
        if let Some(d) = detail {
            line.push_str(&format!(" ({d})"));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn load_illustration_handle(dark: bool) -> Result<rsvg::Handle, glib::Error> {
    let handle = rsvg::Handle::from_data(COMPUTER_SVG)?;
    if !dark {
        handle.set_stylesheet(LIGHT_ILLUSTRATION_CSS)?;
    }
    Ok(handle)
}

fn build_illustration() -> Option<gtk::DrawingArea> {
    let light_handle = match load_illustration_handle(false) {
        Ok(h) => Rc::new(h),
        Err(e) => {
            eprintln!("{APP_NAME}: computer.svg を読めません: {e}");
            return None;
        }
    };
    let dark_handle = match load_illustration_handle(true) {
        Ok(h) => Rc::new(h),
        Err(e) => {
            eprintln!("{APP_NAME}: computer.svg を読めません: {e}");
            return None;
        }
    };

    let area = gtk::DrawingArea::new();
    area.set_accessible_role(gtk::AccessibleRole::Presentation);
    area.set_content_width(ILLUSTRATION_WIDTH);
    area.set_content_height(ILLUSTRATION_HEIGHT);
    area.set_halign(gtk::Align::Center);
    area.add_css_class("about-illustration");

    let style_manager = adw::StyleManager::default();
    let sm_draw = style_manager.clone();
    area.set_draw_func(move |_area, cr, width, height| {
        let handle = if sm_draw.is_dark() {
            &dark_handle
        } else {
            &light_handle
        };
        if let Err(e) = handle.render_document(cr, width as f64, height as f64) {
            eprintln!("{APP_NAME}: 絵を描けませんでした: {e}");
        }
    });

    let signal_id: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::new(RefCell::new(None));
    let sid_realize = Rc::clone(&signal_id);
    let sm_realize = style_manager.clone();
    area.connect_realize(move |w| {
        if sid_realize.borrow().is_none() {
            let weak = w.downgrade();
            let id = sm_realize.connect_dark_notify(move |_| {
                if let Some(widget) = weak.upgrade() {
                    widget.queue_draw();
                }
            });
            *sid_realize.borrow_mut() = Some(id);
        }
    });
    let sid_unrealize = Rc::clone(&signal_id);
    let sm_unrealize = style_manager;
    area.connect_unrealize(move |_| {
        if let Some(id) = sid_unrealize.borrow_mut().take() {
            sm_unrealize.disconnect(id);
        }
    });

    Some(area)
}

fn wrapping_label(width: i32) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    label.set_size_request(width, -1);
    label.set_max_width_chars(1);
    label
}

fn centered_label(text: &str) -> gtk::Label {
    let label = wrapping_label(CONTENT_WIDTH);
    label.set_label(text);
    label.set_justify(gtk::Justification::Center);
    label
}

fn add_grid_row(
    grid: &gtk::Grid,
    row: i32,
    key: &str,
    value: &str,
    detail: Option<&str>,
) -> (gtk::Label, gtk::Label) {
    let key_label = gtk::Label::new(Some(key));
    key_label.set_xalign(1.0);
    key_label.set_yalign(0.0);
    key_label.set_size_request(KEY_WIDTH, -1);
    key_label.set_valign(gtk::Align::Start);
    key_label.add_css_class("about-key");

    let value_label = wrapping_label(VALUE_WIDTH);
    value_label.set_xalign(0.0);
    value_label.set_yalign(0.0);
    value_label.set_markup(&value_markup(value, detail));
    value_label.set_hexpand(true);
    value_label.set_valign(gtk::Align::Start);
    value_label.add_css_class("about-value");

    grid.attach(&key_label, 0, row, 1, 1);
    grid.attach(&value_label, 1, row, 1, 1);
    (key_label, value_label)
}

struct WindowState {
    window: adw::ApplicationWindow,
    desktop_key: gtk::Label,
    desktop_val: gtk::Label,
    shell_query_done: Cell<bool>,
    present_source: RefCell<Option<glib::SourceId>>,
}

impl WindowState {
    fn present_when_ready(self: &Rc<Self>) {
        if self.shell_query_done.get() {
            self.window.present();
            return;
        }
        if self.present_source.borrow().is_none() {
            let state = Rc::clone(self);
            let id = glib::timeout_add_local_once(
                std::time::Duration::from_millis(SHELL_VERSION_WAIT_MS),
                move || {
                    *state.present_source.borrow_mut() = None;
                    state.window.present();
                },
            );
            *self.present_source.borrow_mut() = Some(id);
        }
    }

    fn shell_query_finished(&self) {
        if self.shell_query_done.get() {
            return;
        }
        self.shell_query_done.set(true);
        if let Some(id) = self.present_source.borrow_mut().take() {
            id.remove();
            self.window.present();
        }
    }

    fn show_desktop(&self, version: Option<&str>) {
        let current_desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
        let session = std::env::var("XDG_SESSION_TYPE").ok();
        let Some((val, det)) =
            sysinfo::describe_desktop(version, current_desktop.as_deref(), session.as_deref())
        else {
            return;
        };
        self.desktop_val
            .set_markup(&value_markup(&val, det.as_deref()));
        self.desktop_key.set_visible(true);
        self.desktop_val.set_visible(true);
    }

    fn query_shell_version(self: &Rc<Self>) {
        let state = Rc::clone(self);
        gio::DBusProxy::for_bus(
            gio::BusType::Session,
            gio::DBusProxyFlags::DO_NOT_AUTO_START | gio::DBusProxyFlags::DO_NOT_CONNECT_SIGNALS,
            None,
            "org.ringo.Shell",
            "/org/gnome/Shell",
            "org.gnome.Shell",
            None::<&gio::Cancellable>,
            move |res| {
                let version = res
                    .ok()
                    .and_then(|proxy| proxy.cached_property("ShellVersion"))
                    .and_then(|v| v.str().map(ToString::to_string));
                state.show_desktop(version.as_deref());
                state.shell_query_finished();
            },
        );
    }
}

fn build_window(app: &adw::Application, summary: &sysinfo::Summary) -> Rc<WindowState> {
    let window = adw::ApplicationWindow::new(app);
    window.set_title(Some(APP_NAME));
    window.set_resizable(false);
    window.set_size_request(WINDOW_WIDTH, -1);
    window.add_css_class("about-window");

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_css_class("about-surface");
    window.set_content(Some(&toolbar_view));

    let header = adw::HeaderBar::new();
    header.set_show_title(false);
    header.add_css_class("flat");
    header.add_css_class("about-header");
    toolbar_view.add_top_bar(&header);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_margin_start(SIDE_MARGIN);
    content.set_margin_end(SIDE_MARGIN);
    content.add_css_class("about-content");
    toolbar_view.set_content(Some(&content));

    if let Some(ill) = build_illustration() {
        content.append(&ill);
    }

    let name = centered_label(
        summary
            .computer_name
            .as_deref()
            .unwrap_or("このコンピュータ"),
    );
    name.add_css_class("about-name");
    content.append(&name);

    if let Some(ref model_str) = summary.machine_model {
        let model = centered_label(model_str);
        model.add_css_class("about-model");
        content.append(&model);
    }

    let grid = gtk::Grid::new();
    grid.set_column_spacing(COLUMN_SPACING);
    grid.set_row_spacing(5);
    grid.add_css_class("about-specs");
    content.append(&grid);

    let rows = summary_rows(summary);
    let mut has_kernel = false;
    for (index, (key, value, detail)) in rows.iter().enumerate() {
        add_grid_row(&grid, index as i32, key, value, detail.as_deref());
        if key == "カーネル" {
            has_kernel = true;
        }
    }
    let position = if has_kernel {
        rows.len().saturating_sub(1)
    } else {
        rows.len()
    } as i32;
    grid.insert_row(position);
    let (desktop_key, desktop_val) = add_grid_row(&grid, position, "デスクトップ", "", None);
    desktop_key.set_visible(false);
    desktop_val.set_visible(false);

    let override_settings = std::env::var("NIXOS_SYSTEM_SETTINGS").ok();
    let settings_command = sysinfo::choose_settings_command(
        |p| {
            glib::find_program_in_path(p).map(|pb| pb.to_string_lossy().into_owned())
        },
        override_settings.as_deref(),
    );

    let more = gtk::Button::with_label("詳細情報…");
    more.set_halign(gtk::Align::Center);
    more.add_css_class("about-more");
    more.set_tooltip_text(Some("システム設定の「システム」を開きます"));
    more.set_visible(settings_command.is_some());
    if let Some(cmd) = settings_command {
        let win_weak = window.downgrade();
        more.connect_clicked(move |_| {
            let quoted: Vec<String> = cmd
                .iter()
                .map(|a| glib::shell_quote(a).to_string_lossy().into_owned())
                .collect();
            let cmdline = quoted.join(" ");
            match gio::AppInfo::create_from_commandline(
                &cmdline,
                Some("システム設定"),
                gio::AppInfoCreateFlags::SUPPORTS_STARTUP_NOTIFICATION,
            ) {
                Ok(info) => {
                    let ctx = win_weak
                        .upgrade()
                        .map(|w| gtk::prelude::WidgetExt::display(&w).app_launch_context());
                    if let Err(e) = info.launch(&[], ctx.as_ref()) {
                        eprintln!("{APP_NAME}: 設定を開けませんでした: {e}");
                    }
                }
                Err(e) => eprintln!("{APP_NAME}: 設定を開けませんでした: {e}"),
            }
        });
    }
    content.append(&more);

    let footer = gtk::Label::new(Some("Ringo"));
    footer.add_css_class("about-footer");
    content.append(&footer);

    let state = Rc::new(WindowState {
        window,
        desktop_key,
        desktop_val,
        shell_query_done: Cell::new(false),
        present_source: RefCell::new(None),
    });
    state.query_shell_version();
    state
}

fn install_style(display: &gtk::gdk::Display) -> gtk::CssProvider {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(STYLE_CSS);
    glass::bind_color_scheme(display, &provider);
    gtk::style_context_add_provider_for_display(display, &provider, STYLE_PRIORITY);
    provider
}

fn install_glass(display: &gtk::gdk::Display) -> Option<glass::GlassStyle> {
    glass::install(
        display,
        glass::find_settings("nixos-about"),
        GLASS_SELECTORS,
        GLASS_LIGHT_RGB,
        GLASS_DARK_RGB,
        GLASS_PRIORITY,
    )
}

fn print_summary() -> i32 {
    let summary = sysinfo::collect();
    let shell_version = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)
        .ok()
        .and_then(|bus| {
            bus.call_sync(
                Some("org.ringo.Shell"),
                "/org/gnome/Shell",
                "org.freedesktop.DBus.Properties",
                "Get",
                Some(&("org.gnome.Shell", "ShellVersion").to_variant()),
                Some(glib::VariantTy::new("(v)").unwrap()),
                gio::DBusCallFlags::NO_AUTO_START,
                1000,
                None::<&gio::Cancellable>,
            )
            .ok()
        })
        .and_then(|reply| {
            let boxed: glib::Variant = reply.child_value(0);
            let inner = boxed.get::<glib::Variant>()?;
            inner.str().map(ToString::to_string)
        });
    let current_desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let session = std::env::var("XDG_SESSION_TYPE").ok();
    let desktop = sysinfo::describe_desktop(
        shell_version.as_deref(),
        current_desktop.as_deref(),
        session.as_deref(),
    );
    println!("{}", summary_text(&summary, desktop.as_ref()));
    0
}

fn set_provider_color_scheme(provider: &gtk::CssProvider, dark: bool) {
    if let Some(pspec) = provider.find_property("prefers-color-scheme") {
        if let Some(ec) = glib::EnumClass::with_type(pspec.value_type()) {
            if let Some(v) = ec.to_value_by_nick(if dark { "dark" } else { "light" }) {
                provider.set_property_from_value("prefers-color-scheme", &v);
            }
        }
    }
}

fn self_check() -> i32 {
    gtk::init().expect("gtk init failed for self-check");
    let mut failures: Vec<String> = Vec::new();

    // 1. SVG + LIGHT_ILLUSTRATION_CSS check via librsvg + cairo ImageSurface
    let mut rendered_pixels: Vec<Vec<u8>> = Vec::new();
    for dark in [false, true] {
        match load_illustration_handle(dark) {
            Ok(handle) => {
                match handle.intrinsic_size_in_pixels() {
                    Some((w, h))
                        if h > 0.0
                            && (w / h
                                - ILLUSTRATION_WIDTH as f64 / ILLUSTRATION_HEIGHT as f64)
                                .abs()
                                <= 0.01 => {}
                    Some((w, h)) => failures.push(format!(
                        "computer.svg の縦横比が ILLUSTRATION_SIZE と違います ({w}x{h})"
                    )),
                    None => failures.push("computer.svg のサイズを読めません".to_string()),
                }
                match gtk::cairo::ImageSurface::create(
                    gtk::cairo::Format::ARgb32,
                    ILLUSTRATION_WIDTH,
                    ILLUSTRATION_HEIGHT,
                ) {
                    Ok(mut surface) => {
                        match gtk::cairo::Context::new(&surface) {
                            Ok(cr) => {
                                if let Err(e) = handle.render_document(
                                    &cr,
                                    ILLUSTRATION_WIDTH as f64,
                                    ILLUSTRATION_HEIGHT as f64,
                                ) {
                                    failures.push(format!("computer.svg を描けません: {e}"));
                                }
                                drop(cr);
                                surface.flush();
                                if let Ok(data) = surface.data() {
                                    let any_alpha = data.chunks_exact(4).any(|px| px[3] != 0);
                                    if !any_alpha {
                                        failures.push(
                                            "computer.svg を描いても何も出ません".to_string(),
                                        );
                                    }
                                    rendered_pixels.push(data.to_vec());
                                }
                            }
                            Err(e) => failures.push(format!("Cairo context failed: {e}")),
                        }
                    }
                    Err(e) => failures.push(format!("ImageSurface failed: {e}")),
                }
            }
            Err(e) => failures.push(format!("computer.svg を読めません: {e}")),
        }
    }
    if rendered_pixels.len() == 2 && rendered_pixels[0] == rendered_pixels[1] {
        failures.push("LIGHT_ILLUSTRATION_CSS が computer.svg のどこにも当たりません".to_string());
    }

    // 2. CSS check (light & dark)
    let parse_css = |name: &str, dark: bool, css_text: &str, failures: &mut Vec<String>| -> String {
        let errors: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let provider = gtk::CssProvider::new();
        let err_clone = Rc::clone(&errors);
        provider.connect_parsing_error(move |_p, section, error| {
            err_clone
                .borrow_mut()
                .push(format!("{}: {}", section.to_str(), error));
        });
        set_provider_color_scheme(&provider, dark);
        provider.load_from_string(css_text);
        let label = if dark { "dark" } else { "light" };
        for msg in errors.borrow().iter() {
            failures.push(format!("{name} ({label}) {msg}"));
        }
        provider.to_str().to_string()
    };

    let light_style = parse_css("style.css", false, STYLE_CSS, &mut failures);
    let dark_style = parse_css("style.css", true, STYLE_CSS, &mut failures);
    if light_style == dark_style {
        failures.push(
            "style.css のダーク (@media (prefers-color-scheme: dark)) が読まれていません"
                .to_string(),
        );
    }

    // 3. Liquid Glass schema + CSS check
    std::env::set_var("GSETTINGS_BACKEND", "memory");
    if glass::find_settings("nixos-about").is_none() {
        let dir = std::env::var(glass::SCHEMA_DIR_ENV).unwrap_or_else(|_| "未設定".to_string());
        failures.push(format!(
            "{} の {} を {} ({dir}) から読めません",
            glass::SCHEMA,
            glass::KEY,
            glass::SCHEMA_DIR_ENV
        ));
    }
    for tint in [0.0, glass::DEFAULT_TINT, 1.0] {
        let name = format!("glass.rs の CSS (glass-tint {tint})");
        let text = glass::css(GLASS_SELECTORS, GLASS_LIGHT_RGB, GLASS_DARK_RGB, tint);
        let l = parse_css(&name, false, &text, &mut failures);
        let d = parse_css(&name, true, &text, &mut failures);
        if l == d {
            failures.push(format!(
                "{name} のダーク (@media (prefers-color-scheme: dark)) が読まれていません"
            ));
        }
    }

    for failure in &failures {
        eprintln!("self-check: {failure}");
    }
    if !failures.is_empty() {
        return 1;
    }
    println!("self-check: ok");
    0
}

fn run_app() -> i32 {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::FLAGS_NONE)
        .build();

    let window_state: Rc<RefCell<Option<Rc<WindowState>>>> = Rc::new(RefCell::new(None));
    let _glass_keep: Rc<RefCell<Option<glass::GlassStyle>>> = Rc::new(RefCell::new(None));
    let glass_startup = Rc::clone(&_glass_keep);

    app.connect_startup(move |application| {
        if let Some(display) = gtk::gdk::Display::default() {
            install_style(&display);
            *glass_startup.borrow_mut() = install_glass(&display);
        }

        let quit_action = gio::SimpleAction::new("quit", None);
        let app_clone = application.clone();
        quit_action.connect_activate(move |_, _| {
            app_clone.quit();
        });
        application.add_action(&quit_action);
        application.set_accels_for_action("app.quit", &["<Primary>q"]);
        application.set_accels_for_action("window.close", &["<Primary>w"]);
    });

    let ws_activate = Rc::clone(&window_state);
    app.connect_activate(move |application| {
        if let Some(ref existing) = *ws_activate.borrow() {
            existing.window.present();
            return;
        }
        let summary = sysinfo::collect();
        let state = build_window(application, &summary);
        let ws_destroy = Rc::clone(&ws_activate);
        state.window.connect_destroy(move |_| {
            *ws_destroy.borrow_mut() = None;
        });
        state.present_when_ready();
        *ws_activate.borrow_mut() = Some(state);
    });

    app.run_with_args(&["nixos-about"]).into()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!(
            "使い方: nixos-about [--print]\n\n\
             {APP_NAME}の窓を開きます。\n\n\
               --print        窓を出さず、同じ内容を端末に出す\n\
               --self-check   絵と CSS と面の濃さの設定が読めるかを確かめる (ビルド中の検査用)\n\
               --help         この説明を出す\n"
        );
        return;
    }
    if args.iter().any(|a| a == "--print") {
        std::process::exit(print_summary());
    }
    if args.iter().any(|a| a == "--self-check") {
        std::process::exit(self_check());
    }
    std::process::exit(run_app());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_summary() -> sysinfo::Summary {
        sysinfo::Summary {
            computer_name: Some("nixos".into()),
            machine_model: Some("ASRock B550M Steel Legend".into()),
            cpu: Some(sysinfo::CpuInfo {
                model: "AMD Ryzen 7 5700X3D".into(),
                cores: Some(8),
                threads: 16,
            }),
            gpus: vec![("AMD Radeon RX 7800 XT".into(), Some("16 GB".into()))],
            memory: Some(sysinfo::MemoryInfo {
                size: 64 << 30,
                kind: Some("DDR4".into()),
                speed_mts: Some(3200),
                exact: true,
            }),
            disk: Some(("1.97 TB".into(), "空き 627 GB".into())),
            os: Some((
                "NixOS 26.05 (Yarara)".into(),
                Some("26.05.20260921.1e8bc65".into()),
            )),
            kernel: Some("Linux 7.2.6".into()),
        }
    }

    #[test]
    fn row_layout_and_print_tests() {
        let keys: Vec<String> = summary_rows(&sample_summary())
            .into_iter()
            .map(|(k, _, _)| k)
            .collect();
        assert_eq!(
            keys,
            ["チップ", "グラフィックス", "メモリ", "起動ディスク", "OS", "カーネル"]
        );

        let text = summary_text(
            &sample_summary(),
            Some(&("Ringo 1.0 (Rust/Smithay)".into(), Some("Wayland".into()))),
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "nixos");
        assert_eq!(lines[1], "ASRock B550M Steel Legend");
        assert!(lines[lines.len() - 2].contains("デスクトップ  Ringo 1.0 (Rust/Smithay) (Wayland)"));
        assert!(lines[lines.len() - 1].ends_with("カーネル  Linux 7.2.6"));
    }

    #[test]
    fn markup_escaping_and_unbreakable() {
        assert_eq!(value_markup("A & B <x>", None), "A &amp; B &lt;x&gt;");
        let markup = value_markup("AMD Ryzen 7 5700X3D", Some("8 コア・16 スレッド"));
        assert!(markup.starts_with("AMD Ryzen 7 5700X3D\u{2002}<span "));
        assert!(markup.contains("alpha=\"55%\""));
        assert!(!markup.contains("color"));
    }
}
