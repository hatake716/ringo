//! Ringo Calculator (`org.ringo.Calculator`) — GTK4 / libadwaita calculator with Liquid Glass.

mod eval;

use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;

use adw::prelude::*;
use common_glass as glass;

use crate::eval::{evaluate, format_number, AngleMode};

const APP_ID: &str = "org.ringo.Calculator";
const STYLE_CSS: &str = include_str!("style.css");
const GLASS_SELECTORS: &[&str] = &["window.ringo-calc-window", ".ringo-calc-header"];
const GLASS_LIGHT_RGB: (u8, u8, u8) = (246, 246, 248);
const GLASS_DARK_RGB: (u8, u8, u8) = (38, 41, 49);

#[derive(Clone)]
struct HistoryItem {
    expr: String,
    result: String,
}

struct CalcState {
    entry: gtk::Entry,
    result_label: gtk::Label,
    error_label: gtk::Label,
    history_box: gtk::Box,
    angle: Cell<AngleMode>,
    last_ans: Cell<f64>,
    history: RefCell<Vec<HistoryItem>>,
}

impl CalcState {
    fn preview(&self) {
        let text = self.entry.text().to_string();
        if text.trim().is_empty() {
            self.result_label.set_label(&format_number(self.last_ans.get()));
            self.error_label.set_label("");
            return;
        }
        match evaluate(&text, self.angle.get(), self.last_ans.get()) {
            Ok(v) => {
                self.result_label.set_label(&format_number(v));
                self.error_label.set_label("");
            }
            Err(_) => {
                self.error_label.set_label("");
            }
        }
    }

    fn commit(&self) {
        let expr = self.entry.text().to_string();
        if expr.trim().is_empty() {
            return;
        }
        match evaluate(&expr, self.angle.get(), self.last_ans.get()) {
            Ok(v) => {
                let formatted = format_number(v);
                self.last_ans.set(v);
                self.result_label.set_label(&formatted);
                self.error_label.set_label("");
                let mut hist = self.history.borrow_mut();
                hist.insert(
                    0,
                    HistoryItem {
                        expr,
                        result: formatted.clone(),
                    },
                );
                if hist.len() > 30 {
                    hist.truncate(30);
                }
                drop(hist);
                self.refresh_history();
                self.entry.set_text(&formatted);
                self.entry.set_position(-1);
            }
            Err(err) => {
                self.error_label.set_label(&err);
            }
        }
    }

    fn append_token(&self, tok: &str) {
        let pos = self.entry.position();
        let mut s = self.entry.text().to_string();
        if pos >= 0 {
            let byte_pos = s
                .char_indices()
                .nth(pos as usize)
                .map(|(idx, _)| idx)
                .unwrap_or(s.len());
            s.insert_str(byte_pos, tok);
            let new_pos = pos + tok.chars().count() as i32;
            self.entry.set_text(&s);
            self.entry.set_position(new_pos);
        } else {
            s.push_str(tok);
            self.entry.set_text(&s);
            self.entry.set_position(-1);
        }
        self.preview();
    }

    fn backspace(&self) {
        let mut s = self.entry.text().to_string();
        s.pop();
        self.entry.set_text(&s);
        self.entry.set_position(-1);
        self.preview();
    }

    fn clear_all(&self) {
        self.entry.set_text("");
        self.result_label.set_label("0");
        self.error_label.set_label("");
    }

    fn refresh_history(&self) {
        app_common::clear_box(&self.history_box);
        let hist = self.history.borrow();
        if hist.is_empty() {
            let empty = gtk::Label::new(Some("履歴はまだありません"));
            empty.add_css_class("dimmed");
            empty.set_margin_top(12);
            empty.set_margin_bottom(12);
            self.history_box.append(&empty);
            return;
        }
        for item in hist.iter() {
            let btn = gtk::Button::new();
            btn.add_css_class("flat");
            btn.add_css_class("ringo-calc-history-item");
            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let expr_lbl = gtk::Label::new(Some(&item.expr));
            expr_lbl.set_xalign(1.0);
            expr_lbl.add_css_class("dimmed");
            expr_lbl.add_css_class("caption");
            let res_lbl = gtk::Label::new(Some(&format!("= {}", item.result)));
            res_lbl.set_xalign(1.0);
            res_lbl.add_css_class("heading");
            col.append(&expr_lbl);
            col.append(&res_lbl);
            btn.set_child(Some(&col));
            let entry = self.entry.clone();
            let val = item.result.clone();
            btn.connect_clicked(move |_| {
                entry.set_text(&val);
                entry.set_position(-1);
            });
            self.history_box.append(&btn);
        }
    }
}

fn install_style(display: Option<&gtk::gdk::Display>) -> Result<(), Vec<String>> {
    app_common::validate_css(STYLE_CSS)?;
    let provider = gtk::CssProvider::new();
    provider.load_from_string(STYLE_CSS);
    if let Some(disp) = display.cloned().or_else(gtk::gdk::Display::default) {
        glass::bind_color_scheme(&disp, &provider);
        gtk::style_context_add_provider_for_display(
            &disp,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        if let Some(glass_style) = glass::install(
            &disp,
            glass::find_settings("ringo-calculator"),
            GLASS_SELECTORS,
            GLASS_LIGHT_RGB,
            GLASS_DARK_RGB,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 2,
        ) {
            std::mem::forget(glass_style);
        }
    }
    Ok(())
}

fn make_key(label: &str, css: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.add_css_class("ringo-calc-key");
    if !css.is_empty() {
        btn.add_css_class(css);
    }
    btn.set_hexpand(true);
    btn.set_vexpand(true);
    btn
}

fn build_ui(app: &adw::Application, smoke_test: bool) {
    let _ = install_style(gtk::gdk::Display::default().as_ref());

    let entry = gtk::Entry::new();
    entry.add_css_class("ringo-calc-expr-entry");
    gtk::prelude::EditableExt::set_alignment(&entry, 1.0);
    entry.set_placeholder_text(Some("式を入力 (例: (12+8)*3)"));

    let result_label = gtk::Label::new(Some("0"));
    result_label.add_css_class("ringo-calc-result-label");
    result_label.set_xalign(1.0);
    result_label.set_selectable(true);
    result_label.set_ellipsize(gtk::pango::EllipsizeMode::Start);

    let error_label = gtk::Label::new(Some(""));
    error_label.add_css_class("ringo-calc-error-label");
    error_label.set_xalign(1.0);

    let history_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    history_box.set_margin_start(8);
    history_box.set_margin_end(8);
    history_box.set_margin_top(8);
    history_box.set_margin_bottom(8);

    let state = Rc::new(CalcState {
        entry: entry.clone(),
        result_label: result_label.clone(),
        error_label: error_label.clone(),
        history_box: history_box.clone(),
        angle: Cell::new(AngleMode::Deg),
        last_ans: Cell::new(0.0),
        history: RefCell::new(Vec::new()),
    });
    state.refresh_history();

    let header = adw::HeaderBar::new();
    header.add_css_class("ringo-calc-header");

    let sci_btn = gtk::ToggleButton::with_label("関数");
    sci_btn.add_css_class("ringo-calc-mode-pill");
    sci_btn.set_tooltip_text(Some("関数電卓を表示 / 非表示"));
    header.pack_start(&sci_btn);

    let deg_btn = gtk::ToggleButton::with_label("DEG");
    deg_btn.add_css_class("ringo-calc-mode-pill");
    deg_btn.set_active(true);
    deg_btn.set_tooltip_text(Some("角度単位を DEG / RAD で切替"));
    {
        let st = Rc::clone(&state);
        deg_btn.connect_toggled(move |b| {
            if b.is_active() {
                b.set_label("DEG");
                st.angle.set(AngleMode::Deg);
            } else {
                b.set_label("RAD");
                st.angle.set(AngleMode::Rad);
            }
            st.preview();
        });
    }
    header.pack_start(&deg_btn);

    let hist_scroll = gtk::ScrolledWindow::new();
    hist_scroll.set_min_content_width(240);
    hist_scroll.set_min_content_height(260);
    hist_scroll.set_child(Some(&history_box));
    let hist_pop = gtk::Popover::new();
    hist_pop.set_child(Some(&hist_scroll));
    let hist_btn = gtk::MenuButton::new();
    hist_btn.set_icon_name("document-open-recent-symbolic");
    hist_btn.set_tooltip_text(Some("計算履歴"));
    hist_btn.set_popover(Some(&hist_pop));
    header.pack_end(&hist_btn);

    let copy_btn = gtk::Button::from_icon_name("edit-copy-symbolic");
    copy_btn.set_tooltip_text(Some("結果をコピー"));
    {
        let st = Rc::clone(&state);
        copy_btn.connect_clicked(move |_| {
            if let Some(disp) = gtk::gdk::Display::default() {
                disp.clipboard().set_text(&st.result_label.text());
            }
        });
    }
    header.pack_end(&copy_btn);

    let display_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    display_card.add_css_class("ringo-calc-display-card");
    display_card.append(&entry);
    display_card.append(&result_label);
    display_card.append(&error_label);

    // Scientific keypad (collapsible)
    let sci_grid = gtk::Grid::new();
    sci_grid.set_row_spacing(6);
    sci_grid.set_column_spacing(6);
    sci_grid.set_column_homogeneous(true);
    let sci_keys: &[(&str, &str)] = &[
        ("sin", "sin("),
        ("cos", "cos("),
        ("tan", "tan("),
        ("ln", "ln("),
        ("log", "log("),
        ("√", "sqrt("),
        ("xʸ", "^"),
        ("π", "pi"),
        ("e", "e"),
        ("ans", "ans"),
    ];
    for (idx, &(lbl, tok)) in sci_keys.iter().enumerate() {
        let btn = make_key(lbl, "ringo-calc-key-fn");
        let st = Rc::clone(&state);
        btn.connect_clicked(move |_| st.append_token(tok));
        sci_grid.attach(&btn, (idx % 5) as i32, (idx / 5) as i32, 1, 1);
    }
    let sci_rev = gtk::Revealer::new();
    sci_rev.set_child(Some(&sci_grid));
    sci_rev.set_reveal_child(false);
    sci_rev.set_transition_type(gtk::RevealerTransitionType::SlideDown);
    sci_btn
        .bind_property("active", &sci_rev, "reveal-child")
        .sync_create()
        .build();

    // Main keypad
    let grid = gtk::Grid::new();
    grid.set_row_spacing(8);
    grid.set_column_spacing(8);
    grid.set_column_homogeneous(true);
    grid.set_row_homogeneous(true);
    grid.set_vexpand(true);

    enum Action {
        Clear,
        Back,
        Commit,
        Insert(&'static str),
    }

    let layout: &[(i32, i32, i32, &str, &str, Action)] = &[
        (0, 0, 1, "C", "ringo-calc-key-fn", Action::Clear),
        (1, 0, 1, "⌫", "ringo-calc-key-fn", Action::Back),
        (2, 0, 1, "(", "ringo-calc-key-fn", Action::Insert("(")),
        (3, 0, 1, ")", "ringo-calc-key-fn", Action::Insert(")")),
        (4, 0, 1, "÷", "ringo-calc-key-op", Action::Insert("÷")),
        (0, 1, 1, "7", "", Action::Insert("7")),
        (1, 1, 1, "8", "", Action::Insert("8")),
        (2, 1, 1, "9", "", Action::Insert("9")),
        (3, 1, 1, "%", "ringo-calc-key-fn", Action::Insert("%")),
        (4, 1, 1, "×", "ringo-calc-key-op", Action::Insert("×")),
        (0, 2, 1, "4", "", Action::Insert("4")),
        (1, 2, 1, "5", "", Action::Insert("5")),
        (2, 2, 1, "6", "", Action::Insert("6")),
        (3, 2, 1, "^", "ringo-calc-key-fn", Action::Insert("^")),
        (4, 2, 1, "−", "ringo-calc-key-op", Action::Insert("−")),
        (0, 3, 1, "1", "", Action::Insert("1")),
        (1, 3, 1, "2", "", Action::Insert("2")),
        (2, 3, 1, "3", "", Action::Insert("3")),
        (3, 3, 1, "ans", "ringo-calc-key-fn", Action::Insert("ans")),
        (4, 3, 1, "+", "ringo-calc-key-op", Action::Insert("+")),
        (0, 4, 2, "0", "", Action::Insert("0")),
        (2, 4, 1, ".", "", Action::Insert(".")),
        (3, 4, 2, "=", "ringo-calc-key-op", Action::Commit),
    ];

    for &(col, row, w, lbl, css, ref act) in layout {
        let btn = make_key(lbl, css);
        let st = Rc::clone(&state);
        match act {
            Action::Clear => {
                btn.connect_clicked(move |_| st.clear_all());
            }
            Action::Back => {
                btn.connect_clicked(move |_| st.backspace());
            }
            Action::Commit => {
                btn.connect_clicked(move |_| st.commit());
            }
            Action::Insert(tok) => {
                let t = *tok;
                btn.connect_clicked(move |_| st.append_token(t));
            }
        }
        grid.attach(&btn, col, row, w, 1);
    }

    {
        let st = Rc::clone(&state);
        entry.connect_changed(move |_| st.preview());
    }
    {
        let st = Rc::clone(&state);
        entry.connect_activate(move |_| st.commit());
    }

    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.set_margin_start(14);
    body.set_margin_end(14);
    body.set_margin_top(12);
    body.set_margin_bottom(14);
    body.append(&display_card);
    body.append(&sci_rev);
    body.append(&grid);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));

    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("電卓")
        .default_width(380)
        .default_height(500)
        .content(&toolbar)
        .build();
    win.add_css_class("ringo-calc-window");

    let key_ctrl = gtk::EventControllerKey::new();
    {
        let st = Rc::clone(&state);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            if key == gtk::gdk::Key::Escape {
                st.clear_all();
                return glib::Propagation::Stop;
            }
            if key == gtk::gdk::Key::Return || key == gtk::gdk::Key::KP_Enter {
                st.commit();
                return glib::Propagation::Stop;
            }
            if mods.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && key == gtk::gdk::Key::c
                && st.entry.selection_bounds().is_none()
            {
                if let Some(disp) = gtk::gdk::Display::default() {
                    disp.clipboard().set_text(&st.result_label.text());
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    win.add_controller(key_ctrl);

    win.present();
    entry.grab_focus();

    if smoke_test {
        let app_clone = app.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
            app_clone.quit();
        });
    }
}

fn run_self_check() -> Result<(), String> {
    if gtk::init().is_ok() {
        app_common::validate_css(STYLE_CSS).map_err(|e| format!("CSS error: {}", e.join("; ")))?;
    }
    let v = evaluate("(12 + 8) * 3 / 2", AngleMode::Deg, 0.0)?;
    if (v - 30.0).abs() > 1e-9 {
        return Err(format!("eval mismatch: {v}"));
    }
    let s = evaluate("sin(30)", AngleMode::Deg, 0.0)?;
    if (s - 0.5).abs() > 1e-9 {
        return Err(format!("sin(30) mismatch: {s}"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut smoke_test = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--version" => {
                println!("ringo-calculator {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("ringo-calculator [--self-check] [--smoke-test] [--version]");
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                return match run_self_check() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("ringo-calculator self-check failed: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--smoke-test" => smoke_test = true,
            other => {
                eprintln!("ringo-calculator: unknown option: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let flags = if smoke_test {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::FLAGS_NONE
    };
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();
    app.connect_activate(move |a| build_ui(a, smoke_test));
    let code = app.run_with_args::<&str>(&[]);
    if code.value() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_is_valid() {
        if gtk::init().is_err() {
            return;
        }
        assert!(app_common::validate_css(STYLE_CSS).is_ok());
    }
}
