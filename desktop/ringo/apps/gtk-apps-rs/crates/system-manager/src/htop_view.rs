//! Interactive graphical htop process manager view and dialogs.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use app_common::{clear_box, make_box, make_label};
use pango::EllipsizeMode;

use crate::htop_core::{
    build_display_rows, collect_sorted_users, format_bytes_compact, format_cpu_time,
    format_uptime, get_cpu_affinity, read_process_details, send_signal, send_signal_elevated,
    set_cpu_affinity, set_cpu_affinity_elevated, set_nice, set_nice_elevated, state_description,
    ActionResult, DisplayProcessRow, HtopSnapshot, ProcessInfo, ProcessViewOptions, SortDir,
    SortField, UserFilter, SIGNALS,
};
use crate::htop_widgets::{BarSegment, CpuCoresCanvas, HtopPalette, StackedBarCanvas};
use crate::scale::{scaled_i32, scaled_spacing, LayoutState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ColumnSpec {
    pub id: &'static str,
    pub visible: bool,
    pub fixed_width: i32,
}

pub(crate) fn column_layout_for_width(content_width: i32, scale: f64) -> [ColumnSpec; 10] {
    let w_pid = scaled_i32(70, scale, 46);
    let w_user = scaled_i32(84, scale, 62);
    let w_ni = scaled_i32(42, scale, 32);
    let w_state = scaled_i32(34, scale, 26);
    let w_cpu = scaled_i32(96, scale, 68);
    let w_mem = scaled_i32(96, scale, 68);
    let w_res = scaled_i32(66, scale, 50);
    let w_virt = scaled_i32(66, scale, 50);
    let w_shr = scaled_i32(62, scale, 48);
    let w_time = scaled_i32(80, scale, 62);

    let show_all = content_width >= 900;
    let show_mid = content_width >= 760;
    let show_user = content_width >= 620;
    let show_res = content_width >= 490;

    [
        ColumnSpec { id: "pid", visible: true, fixed_width: w_pid },
        ColumnSpec { id: "user", visible: show_user, fixed_width: w_user },
        ColumnSpec { id: "ni", visible: show_mid, fixed_width: w_ni },
        ColumnSpec { id: "state", visible: show_user, fixed_width: w_state },
        ColumnSpec { id: "cpu", visible: true, fixed_width: w_cpu },
        ColumnSpec { id: "mem", visible: true, fixed_width: w_mem },
        ColumnSpec { id: "res", visible: show_res, fixed_width: w_res },
        ColumnSpec { id: "virt", visible: show_all, fixed_width: w_virt },
        ColumnSpec { id: "shr", visible: show_all, fixed_width: w_shr },
        ColumnSpec { id: "time", visible: show_mid, fixed_width: w_time },
    ]
}

#[derive(Clone)]
struct RowObjectData {
    row: DisplayProcessRow,
    clk_tck: u64,
    show_full_cmdline: bool,
    tree_view: bool,
}

fn state_css_class(state: char) -> &'static str {
    match state {
        'R' => "sm-state-r",
        'S' => "sm-state-s",
        'D' => "sm-state-d",
        'Z' => "sm-state-z",
        'T' | 't' => "sm-state-t",
        _ => "sm-state-other",
    }
}

fn sort_field_from_col_id(id: Option<&str>) -> Option<SortField> {
    match id {
        Some("pid") => Some(SortField::Pid),
        Some("user") => Some(SortField::User),
        Some("ni") => Some(SortField::Nice),
        Some("state") => Some(SortField::State),
        Some("cpu") => Some(SortField::Cpu),
        Some("mem") => Some(SortField::Mem),
        Some("res") => Some(SortField::Res),
        Some("virt") => Some(SortField::Virt),
        Some("shr") => Some(SortField::Shr),
        Some("time") => Some(SortField::Time),
        Some("command") => Some(SortField::Command),
        _ => None,
    }
}

fn escape_markup(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

fn show_toast(overlay: &adw::ToastOverlay, msg: &str) {
    let toast = adw::Toast::builder().title(msg).timeout(4).build();
    overlay.add_toast(toast);
}

fn handle_action_result(
    window: &adw::ApplicationWindow,
    overlay: &adw::ToastOverlay,
    result: ActionResult,
    success_msg: &str,
    elevate_prompt: &str,
    elevate_fn: impl FnOnce() -> ActionResult + 'static,
    on_done: Rc<dyn Fn()>,
) {
    match result {
        ActionResult::Ok => {
            show_toast(overlay, success_msg);
            on_done();
        }
        ActionResult::Error(msg) => {
            show_toast(overlay, &msg);
        }
        ActionResult::PermissionDenied(reason) => {
            let dlg = adw::AlertDialog::builder()
                .heading("管理者権限が必要です")
                .body(format!("{reason}\n\n{elevate_prompt}"))
                .build();
            dlg.add_response("cancel", "キャンセル");
            dlg.add_response("elevate", "管理者権限で実行");
            dlg.set_response_appearance("elevate", adw::ResponseAppearance::Suggested);
            dlg.set_default_response(Some("elevate"));
            dlg.set_close_response("cancel");

            let ov = overlay.clone();
            let ok_msg = success_msg.to_string();
            let ef = RefCell::new(Some(elevate_fn));
            dlg.connect_response(None, move |_, resp| {
                if resp == "elevate" {
                    if let Some(f) = ef.borrow_mut().take() {
                        match f() {
                            ActionResult::Ok => {
                                show_toast(&ov, &ok_msg);
                                on_done();
                            }
                            ActionResult::Error(e) | ActionResult::PermissionDenied(e) => {
                                show_toast(&ov, &e);
                            }
                        }
                    }
                }
            });
            dlg.present(Some(window));
        }
    }
}

fn confirm_and_send_signal(
    window: &adw::ApplicationWindow,
    overlay: &adw::ToastOverlay,
    proc_info: &ProcessInfo,
    sig: i32,
    sig_name: &'static str,
    destructive: bool,
    on_done: Rc<dyn Fn()>,
) {
    let pid = proc_info.pid;
    let is_self = pid == std::process::id() as i32;
    let is_init = pid == 1;
    let needs_confirm = destructive || is_self || is_init;

    let run = {
        let w = window.clone();
        let ov = overlay.clone();
        let on_d = on_done.clone();
        let comm = proc_info.comm.clone();
        move || {
            let res = send_signal(pid, sig);
            let ok_msg = format!("{comm} (PID {pid}) に {sig_name} を送信しました");
            let prompt = format!("pkexec を使用して PID {pid} ({comm}) に {sig_name} を送信しますか？");
            handle_action_result(
                &w,
                &ov,
                res,
                &ok_msg,
                &prompt,
                move || send_signal_elevated(pid, sig),
                on_d,
            );
        }
    };

    if !needs_confirm {
        run();
        return;
    }

    let heading = if is_init {
        "PID 1 へのシグナル送信"
    } else if is_self {
        "システム管理自身へのシグナル送信"
    } else {
        "プロセスを強制終了しますか？"
    };
    let mut body = format!(
        "{} (PID {}) に {} を送信します。",
        proc_info.comm, pid, sig_name
    );
    if is_init {
        body.push_str("\n\n警告: PID 1 (systemd/init) を終了するとシステム全体が停止します。");
    } else if is_self {
        body.push_str("\n\n警告: このアプリ自身にシグナルを送信しようとしています。");
    } else if destructive {
        body.push_str("\n\n未保存のデータは失われる可能性があります。");
    }

    let dlg = adw::AlertDialog::builder().heading(heading).body(body).build();
    dlg.add_response("cancel", "キャンセル");
    dlg.add_response("send", &format!("{sig_name} を送信"));
    dlg.set_response_appearance("send", adw::ResponseAppearance::Destructive);
    dlg.set_default_response(Some("cancel"));
    dlg.set_close_response("cancel");
    let run_cell = RefCell::new(Some(run));
    dlg.connect_response(None, move |_, resp| {
        if resp == "send" {
            if let Some(f) = run_cell.borrow_mut().take() {
                f();
            }
        }
    });
    dlg.present(Some(window));
}

fn show_signal_dialog(
    window: &adw::ApplicationWindow,
    overlay: &adw::ToastOverlay,
    proc_info: &ProcessInfo,
    on_done: Rc<dyn Fn()>,
) {
    let dlg = adw::Dialog::builder()
        .title("シグナルを送信")
        .content_width(420)
        .can_close(true)
        .build();
    dlg.add_css_class("system-manager");
    dlg.add_css_class("system-manager-dialog");

    let tv = adw::ToolbarView::new();
    let hdr = adw::HeaderBar::new();
    hdr.add_css_class("sm-dialog-header");
    hdr.set_show_start_title_buttons(false);
    hdr.set_show_end_title_buttons(false);
    hdr.set_title_widget(Some(&adw::WindowTitle::new(
        "シグナルを送信",
        &format!("PID {} · {}", proc_info.pid, proc_info.comm),
    )));
    let cancel_btn = gtk::Button::with_label("キャンセル");
    let send_btn = gtk::Button::with_label("送信");
    send_btn.add_css_class("destructive-action");
    hdr.pack_start(&cancel_btn);
    hdr.pack_end(&send_btn);
    tv.add_top_bar(&hdr);

    let body_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .vexpand(true)
        .build();
    let body = make_box(true, 10, "sm-page");
    let selected = Rc::new(Cell::new(0usize));
    let list_card = make_box(true, 4, "sm-card");
    let mut first_btn: Option<gtk::CheckButton> = None;
    for (idx, spec) in SIGNALS.iter().enumerate() {
        let btn = gtk::CheckButton::with_label(&format!("{:>2}  {}", spec.num, spec.label));
        if let Some(ref g) = first_btn {
            btn.set_group(Some(g));
        } else {
            btn.set_active(true);
            first_btn = Some(btn.clone());
        }
        let sel_c = selected.clone();
        btn.connect_toggled(move |b| {
            if b.is_active() {
                sel_c.set(idx);
            }
        });
        list_card.append(&btn);
    }
    body.append(&list_card);
    if proc_info.pid == 1 || proc_info.pid == std::process::id() as i32 {
        body.append(&make_label(
            "注意: システム重要プロセスまたはこのアプリ自身です。",
            "sm-caption",
            true,
            false,
            false,
        ));
    }
    body_scroll.set_child(Some(&body));
    tv.set_content(Some(&body_scroll));
    dlg.set_child(Some(&tv));

    {
        let d = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            let _ = d.close();
        });
    }
    {
        let d = dlg.clone();
        let w = window.clone();
        let ov = overlay.clone();
        let p = proc_info.clone();
        let sel = selected;
        send_btn.connect_clicked(move |_| {
            let spec = SIGNALS[sel.get()];
            let _ = d.close();
            confirm_and_send_signal(&w, &ov, &p, spec.num, spec.name, spec.destructive, on_done.clone());
        });
    }

    dlg.present(Some(window));
}

fn show_nice_dialog(
    window: &adw::ApplicationWindow,
    overlay: &adw::ToastOverlay,
    proc_info: &ProcessInfo,
    on_done: Rc<dyn Fn()>,
) {
    let dlg = adw::Dialog::builder()
        .title("優先度 (Nice) を変更")
        .content_width(420)
        .can_close(true)
        .build();
    dlg.add_css_class("system-manager");
    dlg.add_css_class("system-manager-dialog");

    let tv = adw::ToolbarView::new();
    let hdr = adw::HeaderBar::new();
    hdr.add_css_class("sm-dialog-header");
    hdr.set_show_start_title_buttons(false);
    hdr.set_show_end_title_buttons(false);
    hdr.set_title_widget(Some(&adw::WindowTitle::new(
        "優先度 (Nice) を変更",
        &format!("PID {} · {}", proc_info.pid, proc_info.comm),
    )));
    let cancel_btn = gtk::Button::with_label("キャンセル");
    let apply_btn = gtk::Button::with_label("適用");
    apply_btn.add_css_class("suggested-action");
    hdr.pack_start(&cancel_btn);
    hdr.pack_end(&apply_btn);
    tv.add_top_bar(&hdr);

    let body_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .vexpand(true)
        .build();
    let body = make_box(true, 12, "sm-page");
    let card = make_box(true, 10, "sm-card");
    card.append(&make_label(
        "値が小さいほど優先度が高くなります（-20 最高 〜 +19 最低）。優先度を上げるには管理者権限が必要です。",
        "sm-muted",
        true,
        false,
        false,
    ));

    let row = make_box(false, 12, "");
    row.set_valign(gtk::Align::Center);
    let lbl = make_label("Nice 値", "sm-detail semibold", false, false, false);
    lbl.set_hexpand(true);
    let spin = gtk::SpinButton::with_range(-20.0, 19.0, 1.0);
    spin.set_value(proc_info.nice.clamp(-20, 19) as f64);
    spin.set_digits(0);
    row.append(&lbl);
    row.append(&spin);
    card.append(&row);

    let presets = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(3)
        .max_children_per_line(6)
        .column_spacing(6)
        .row_spacing(6)
        .build();
    for (label, val) in [
        ("-10 高", -10.0),
        ("-5 やや高", -5.0),
        ("0 標準", 0.0),
        ("5 やや低", 5.0),
        ("10 低", 10.0),
        ("19 最低", 19.0),
    ] {
        let b = gtk::Button::with_label(label);
        b.add_css_class("sm-toggle-pill");
        let s = spin.clone();
        b.connect_clicked(move |_| s.set_value(val));
        presets.append(&b);
    }
    card.append(&presets);
    body.append(&card);
    body_scroll.set_child(Some(&body));
    tv.set_content(Some(&body_scroll));
    dlg.set_child(Some(&tv));

    {
        let d = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            let _ = d.close();
        });
    }
    {
        let d = dlg.clone();
        let w = window.clone();
        let ov = overlay.clone();
        let pid = proc_info.pid;
        let comm = proc_info.comm.clone();
        apply_btn.connect_clicked(move |_| {
            let val = spin.value_as_int().clamp(-20, 19);
            let _ = d.close();
            let res = set_nice(pid, val);
            let ok = format!("{comm} (PID {pid}) の Nice 値を {val} に変更しました");
            let prompt = format!("pkexec (renice) を使用して PID {pid} の Nice 値を {val} に変更しますか？");
            handle_action_result(
                &w,
                &ov,
                res,
                &ok,
                &prompt,
                move || set_nice_elevated(pid, val),
                on_done.clone(),
            );
        });
    }

    dlg.present(Some(window));
}

fn show_affinity_dialog(
    window: &adw::ApplicationWindow,
    overlay: &adw::ToastOverlay,
    proc_info: &ProcessInfo,
    num_cpus: usize,
    on_done: Rc<dyn Fn()>,
) {
    let cur_mask = match get_cpu_affinity(proc_info.pid, num_cpus) {
        Ok(m) => m,
        Err(e) => {
            show_toast(overlay, &e);
            return;
        }
    };

    let dlg = adw::Dialog::builder()
        .title("CPU アフィニティ")
        .content_width(480)
        .can_close(true)
        .build();
    dlg.add_css_class("system-manager");
    dlg.add_css_class("system-manager-dialog");

    let tv = adw::ToolbarView::new();
    let hdr = adw::HeaderBar::new();
    hdr.add_css_class("sm-dialog-header");
    hdr.set_show_start_title_buttons(false);
    hdr.set_show_end_title_buttons(false);
    hdr.set_title_widget(Some(&adw::WindowTitle::new(
        "CPU アフィニティ",
        &format!("PID {} · {}", proc_info.pid, proc_info.comm),
    )));
    let cancel_btn = gtk::Button::with_label("キャンセル");
    let apply_btn = gtk::Button::with_label("適用");
    apply_btn.add_css_class("suggested-action");
    hdr.pack_start(&cancel_btn);
    hdr.pack_end(&apply_btn);
    tv.add_top_bar(&hdr);

    let body = make_box(true, 12, "sm-page");
    let card = make_box(true, 10, "sm-card");
    card.append(&make_label(
        "このプロセスが実行できる論理 CPU コアを選択してください。",
        "sm-muted",
        true,
        false,
        false,
    ));

    let checks: Rc<Vec<gtk::CheckButton>> = Rc::new(
        cur_mask
            .iter()
            .enumerate()
            .map(|(idx, &on)| {
                let c = gtk::CheckButton::with_label(&format!("CPU {idx}"));
                c.set_active(on);
                c
            })
            .collect(),
    );

    let presets = adw::WrapBox::new();
    presets.set_child_spacing(6);
    presets.set_line_spacing(6);
    let total = checks.len();
    for (label, mode) in [
        ("すべて", 0u8),
        ("前半", 1),
        ("後半", 2),
        ("偶数", 3),
        ("奇数", 4),
    ] {
        let b = gtk::Button::with_label(label);
        b.add_css_class("sm-toggle-pill");
        let ch = checks.clone();
        b.connect_clicked(move |_| {
            let half = (total / 2).max(1);
            for (i, c) in ch.iter().enumerate() {
                let on = match mode {
                    0 => true,
                    1 => i < half,
                    2 => i >= total.saturating_sub(half),
                    3 => i % 2 == 0,
                    _ => i % 2 == 1,
                };
                c.set_active(on);
            }
        });
        presets.append(&b);
    }
    card.append(&presets);

    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(2)
        .max_children_per_line(4)
        .homogeneous(true)
        .column_spacing(8)
        .row_spacing(6)
        .build();
    for c in checks.iter() {
        flow.append(c);
    }
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(280)
        .propagate_natural_height(true)
        .child(&flow)
        .build();
    card.append(&sc);
    body.append(&card);
    tv.set_content(Some(&body));
    dlg.set_child(Some(&tv));

    {
        let d = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            let _ = d.close();
        });
    }
    {
        let d = dlg.clone();
        let w = window.clone();
        let ov = overlay.clone();
        let pid = proc_info.pid;
        let comm = proc_info.comm.clone();
        let ch = checks;
        apply_btn.connect_clicked(move |_| {
            let mask: Vec<bool> = ch.iter().map(|c| c.is_active()).collect();
            if !mask.iter().any(|&b| b) {
                show_toast(&ov, "少なくとも 1 つの CPU コアを選択してください");
                return;
            }
            let _ = d.close();
            let res = set_cpu_affinity(pid, &mask);
            let ok = format!("{comm} (PID {pid}) の CPU 割当を更新しました");
            let prompt = format!("pkexec (taskset) を使用して PID {pid} の CPU 割当を変更しますか？");
            handle_action_result(
                &w,
                &ov,
                res,
                &ok,
                &prompt,
                move || set_cpu_affinity_elevated(pid, &mask),
                on_done.clone(),
            );
        });
    }

    dlg.present(Some(window));
}

fn kv_row(key: &str, val: &str) -> gtk::Box {
    let row = make_box(false, 12, "sm-list-row");
    let k = make_label(key, "sm-muted", true, false, false);
    k.set_width_request(104);
    k.set_valign(gtk::Align::Start);
    let v = make_label(val, "sm-detail sm-mono", true, true, false);
    v.set_hexpand(true);
    row.append(&k);
    row.append(&v);
    row
}

fn show_inspector_dialog(
    window: &adw::ApplicationWindow,
    overlay: &adw::ToastOverlay,
    proc_info: &ProcessInfo,
    clk_tck: u64,
    num_cpus: usize,
    on_done: Rc<dyn Fn()>,
) {
    let dlg = adw::Dialog::builder()
        .title("プロセス詳細")
        .content_width(760)
        .content_height(640)
        .can_close(true)
        .build();
    dlg.add_css_class("system-manager");
    dlg.add_css_class("system-manager-dialog");

    let tv = adw::ToolbarView::new();
    let hdr = adw::HeaderBar::new();
    hdr.add_css_class("sm-dialog-header");
    hdr.set_show_start_title_buttons(false);
    hdr.set_show_end_title_buttons(false);
    hdr.set_title_widget(Some(&adw::WindowTitle::new(
        &proc_info.comm,
        &format!("PID {} · {}", proc_info.pid, proc_info.user),
    )));
    let close_btn = gtk::Button::with_label("閉じる");
    let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh_btn.set_tooltip_text(Some("最新情報に更新"));
    hdr.pack_start(&close_btn);
    hdr.pack_end(&refresh_btn);
    tv.add_top_bar(&hdr);

    let root = make_box(true, 10, "sm-page");
    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .vexpand(true)
        .build();
    let switcher = gtk::StackSwitcher::builder()
        .stack(&stack)
        .halign(gtk::Align::Center)
        .build();
    switcher.add_css_class("sm-segmented");
    root.append(&switcher);

    let basic_box = make_box(true, 0, "sm-grouped-list");
    let basic_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&basic_box)
        .build();
    stack.add_titled(&basic_scroll, Some("basic"), "基本情報");

    let mem_box = make_box(true, 0, "sm-grouped-list");
    let mem_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&mem_box)
        .build();
    stack.add_titled(&mem_scroll, Some("mem"), "メモリ・I/O");

    let env_wrap = make_box(true, 8, "");
    let env_search = gtk::SearchEntry::builder()
        .placeholder_text("環境変数名・値で絞り込み…")
        .build();
    let env_list = make_box(true, 0, "sm-grouped-list");
    let env_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&env_list)
        .build();
    env_wrap.append(&env_search);
    env_wrap.append(&env_scroll);
    stack.add_titled(&env_wrap, Some("env"), "環境変数");

    let fd_wrap = make_box(true, 8, "");
    let fd_search = gtk::SearchEntry::builder()
        .placeholder_text("FD 番号・パスで絞り込み…")
        .build();
    let fd_note = make_label("", "sm-caption", true, false, false);
    let fd_list = make_box(true, 0, "sm-grouped-list");
    let fd_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&fd_list)
        .build();
    fd_wrap.append(&fd_search);
    fd_wrap.append(&fd_note);
    fd_wrap.append(&fd_scroll);
    stack.add_titled(&fd_wrap, Some("fd"), "ファイル (FD)");

    root.append(&stack);

    // Quick action bar at bottom of inspector
    let action_bar = adw::WrapBox::new();
    action_bar.set_child_spacing(6);
    action_bar.set_line_spacing(6);
    action_bar.set_align(1.0);
    let b_nice = gtk::Button::with_label("Nice 変更…");
    let b_aff = gtk::Button::with_label("CPU 割当…");
    let b_sig = gtk::Button::with_label("シグナル送信…");
    let b_term = gtk::Button::with_label("終了");
    let b_kill = gtk::Button::with_label("強制終了");
    b_kill.add_css_class("destructive-action");
    action_bar.append(&b_nice);
    action_bar.append(&b_aff);
    action_bar.append(&b_sig);
    action_bar.append(&b_term);
    action_bar.append(&b_kill);
    root.append(&action_bar);

    tv.set_content(Some(&root));
    dlg.set_child(Some(&tv));

    let cached_env: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let cached_env_err: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let cached_fd: Rc<RefCell<Vec<(u64, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let cached_fd_err: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let render_env = {
        let env_list = env_list.clone();
        let env_search = env_search.clone();
        let cached_env = cached_env.clone();
        let cached_env_err = cached_env_err.clone();
        Rc::new(move || {
            clear_box(&env_list);
            if let Some(ref e) = *cached_env_err.borrow() {
                env_list.append(&kv_row("取得エラー", e));
                return;
            }
            let needle = env_search.text().to_string().to_lowercase();
            let items = cached_env.borrow();
            let mut shown = 0usize;
            for (k, v) in items.iter() {
                if !needle.is_empty()
                    && !k.to_lowercase().contains(&needle)
                    && !v.to_lowercase().contains(&needle)
                {
                    continue;
                }
                env_list.append(&kv_row(k, v));
                shown += 1;
                if shown >= 300 {
                    break;
                }
            }
            if shown == 0 {
                env_list.append(&kv_row("結果", "一致する環境変数がありません"));
            }
        })
    };

    let render_fd = {
        let fd_list = fd_list.clone();
        let fd_search = fd_search.clone();
        let cached_fd = cached_fd.clone();
        let cached_fd_err = cached_fd_err.clone();
        Rc::new(move || {
            clear_box(&fd_list);
            if let Some(ref e) = *cached_fd_err.borrow() {
                fd_list.append(&kv_row("取得エラー", e));
                return;
            }
            let needle = fd_search.text().to_string().to_lowercase();
            let items = cached_fd.borrow();
            let mut shown = 0usize;
            for (num, target) in items.iter() {
                let key = num.to_string();
                if !needle.is_empty()
                    && !key.contains(&needle)
                    && !target.to_lowercase().contains(&needle)
                {
                    continue;
                }
                fd_list.append(&kv_row(&key, target));
                shown += 1;
            }
            if shown == 0 {
                fd_list.append(&kv_row("結果", "一致するファイル記述子がありません"));
            }
        })
    };

    let populate = {
        let pid = proc_info.pid;
        let basic_box = basic_box.clone();
        let mem_box = mem_box.clone();
        let fd_note = fd_note.clone();
        let cached_env = cached_env.clone();
        let cached_env_err = cached_env_err.clone();
        let cached_fd = cached_fd.clone();
        let cached_fd_err = cached_fd_err.clone();
        let r_env = render_env.clone();
        let r_fd = render_fd.clone();
        Rc::new(move || {
            clear_box(&basic_box);
            clear_box(&mem_box);
            match read_process_details(pid) {
                Ok(d) => {
                    basic_box.append(&kv_row("PID / PPID", &format!("{} / {}", d.pid, d.ppid)));
                    basic_box.append(&kv_row("PGRP / Session", &format!("{} / {}", d.pgrp, d.session)));
                    basic_box.append(&kv_row("ユーザー / UID", &format!("{} ({})", d.user, d.uid)));
                    basic_box.append(&kv_row("状態", &format!("{} — {}", d.state, state_description(d.state))));
                    basic_box.append(&kv_row("Nice / Priority", &format!("{} / {}", d.nice, d.priority)));
                    basic_box.append(&kv_row("スレッド数", &d.num_threads.to_string()));
                    basic_box.append(&kv_row("最終実行コア", &if d.processor >= 0 { format!("CPU {}", d.processor) } else { "—".to_string() }));
                    basic_box.append(&kv_row("OOM スコア", &d.oom_score.map_or("—".to_string(), |v| v.to_string())));
                    basic_box.append(&kv_row("実行ファイル", d.exe.as_deref().unwrap_or("—")));
                    basic_box.append(&kv_row("作業ディレクトリ", d.cwd.as_deref().unwrap_or("—")));
                    basic_box.append(&kv_row("コマンドライン", if d.cmdline.is_empty() { "—" } else { &d.cmdline }));
                    basic_box.append(&kv_row("cgroup", d.cgroup.as_deref().unwrap_or("—")));

                    mem_box.append(&kv_row("常駐メモリ (RSS)", &format_bytes_compact(d.rss_bytes)));
                    mem_box.append(&kv_row("仮想メモリ (VIRT)", &format_bytes_compact(d.vsize_bytes)));
                    mem_box.append(&kv_row("共有メモリ (SHR)", &format_bytes_compact(d.shr_bytes)));
                    mem_box.append(&kv_row("スワップ (VmSwap)", &format_bytes_compact(d.swap_bytes)));
                    mem_box.append(&kv_row("ページフォールト", &format!("minor {}  /  major {}", d.minflt, d.majflt)));
                    mem_box.append(&kv_row(
                        "CPU 時間",
                        &format!(
                            "合計 {} (ユーザー {} / システム {})",
                            format_cpu_time(d.utime_ticks.saturating_add(d.stime_ticks), clk_tck),
                            format_cpu_time(d.utime_ticks, clk_tck),
                            format_cpu_time(d.stime_ticks, clk_tck)
                        ),
                    ));
                    if let Some(ref e) = d.io_error {
                        mem_box.append(&kv_row("ストレージ I/O", e));
                    } else {
                        mem_box.append(&kv_row("read / write (rchar/wchar)", &format!("{} / {}", d.rchar.map_or("—".into(), format_bytes_compact), d.wchar.map_or("—".into(), format_bytes_compact))));
                        mem_box.append(&kv_row("実ディスク R / W", &format!("{} / {}", d.read_bytes.map_or("—".into(), format_bytes_compact), d.write_bytes.map_or("—".into(), format_bytes_compact))));
                    }

                    *cached_env.borrow_mut() = d.environ;
                    *cached_env_err.borrow_mut() = d.environ_error;
                    *cached_fd.borrow_mut() = d.fds;
                    *cached_fd_err.borrow_mut() = d.fd_error;
                    if d.fd_total > 512 {
                        fd_note.set_label(&format!("合計 {} 個（先頭 512 件を表示）", d.fd_total));
                    } else {
                        fd_note.set_label(&format!("合計 {} 個のファイル記述子", d.fd_total));
                    }
                    r_env();
                    r_fd();
                }
                Err(e) => {
                    basic_box.append(&kv_row("エラー", &e));
                    mem_box.append(&kv_row("エラー", &e));
                }
            }
        })
    };

    populate();

    {
        let r = render_env;
        env_search.connect_search_changed(move |_| r());
    }
    {
        let r = render_fd;
        fd_search.connect_search_changed(move |_| r());
    }
    {
        let p = populate;
        refresh_btn.connect_clicked(move |_| p());
    }
    {
        let d = dlg.clone();
        close_btn.connect_clicked(move |_| {
            let _ = d.close();
        });
    }
    {
        let w = window.clone();
        let ov = overlay.clone();
        let p = proc_info.clone();
        let od = on_done.clone();
        b_nice.connect_clicked(move |_| show_nice_dialog(&w, &ov, &p, od.clone()));
    }
    {
        let w = window.clone();
        let ov = overlay.clone();
        let p = proc_info.clone();
        let od = on_done.clone();
        b_aff.connect_clicked(move |_| show_affinity_dialog(&w, &ov, &p, num_cpus, od.clone()));
    }
    {
        let w = window.clone();
        let ov = overlay.clone();
        let p = proc_info.clone();
        let od = on_done.clone();
        b_sig.connect_clicked(move |_| show_signal_dialog(&w, &ov, &p, od.clone()));
    }
    {
        let w = window.clone();
        let ov = overlay.clone();
        let p = proc_info.clone();
        let od = on_done.clone();
        let d = dlg.clone();
        b_term.connect_clicked(move |_| {
            let _ = d.close();
            confirm_and_send_signal(&w, &ov, &p, libc::SIGTERM, "SIGTERM", false, od.clone());
        });
    }
    {
        let w = window.clone();
        let ov = overlay.clone();
        let p = proc_info.clone();
        let od = on_done;
        let d = dlg.clone();
        b_kill.connect_clicked(move |_| {
            let _ = d.close();
            confirm_and_send_signal(&w, &ov, &p, libc::SIGKILL, "SIGKILL", true, od.clone());
        });
    }

    dlg.present(Some(window));
}

// ---------------------------------------------------------------------------
// ProcessManagerView
// ---------------------------------------------------------------------------

pub struct ProcessManagerView {
    pub widget: gtk::Box,
    window: adw::ApplicationWindow,
    overlay: adw::ToastOverlay,
    meter_card: gtk::Box,
    meter_sep: gtk::Separator,
    right_col: gtk::Box,
    ctrl_top: gtk::Box,
    ctrl_bot: adw::WrapBox,
    action_bar: gtk::Box,
    btn_scroll: gtk::ScrolledWindow,
    columns: RefCell<HashMap<&'static str, gtk::ColumnViewColumn>>,
    cores_canvas: CpuCoresCanvas,
    mem_bar: StackedBarCanvas,
    mem_summary: gtk::Label,
    swap_bar: StackedBarCanvas,
    swap_summary: gtk::Label,
    tasks_summary: gtk::Label,
    load_summary: gtk::Label,
    uptime_summary: gtk::Label,

    user_dropdown: gtk::DropDown,
    user_model: gtk::StringList,
    user_values: RefCell<Vec<String>>,
    syncing_users: Cell<bool>,
    count_label: gtk::Label,

    column_view: gtk::ColumnView,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    proc_scroll: gtk::ScrolledWindow,
    ctx_popover: gtk::Popover,

    opts: RefCell<ProcessViewOptions>,
    show_full_cmdline: Cell<bool>,
    current_uid: u32,
    last_snapshot: RefCell<Option<HtopSnapshot>>,
    displayed_rows: RefCell<Vec<DisplayProcessRow>>,
    selected_pid: Cell<Option<i32>>,
    syncing_list: Cell<bool>,
    syncing_sort: Cell<bool>,

    selected_lbl: gtk::Label,
    action_buttons: Vec<gtk::Button>,

    on_toggle_pause: RefCell<Option<Rc<dyn Fn()>>>,
    on_request_refresh: RefCell<Option<Rc<dyn Fn()>>>,
}

impl ProcessManagerView {
    pub fn new(
        window: adw::ApplicationWindow,
        overlay: adw::ToastOverlay,
        current_uid: u32,
    ) -> Rc<Self> {
        let widget = make_box(true, 10, "sm-proc-page");
        widget.set_vexpand(true);
        widget.set_hexpand(true);

        // 1. Compact htop top meter card
        let meter_card = make_box(false, 16, "sm-card sm-htop-header");
        let cores_col = make_box(true, 4, "");
        cores_col.set_hexpand(true);
        let cores_canvas = CpuCoresCanvas::new(true);
        cores_col.append(&cores_canvas.widget);

        let right_col = make_box(true, 6, "");
        right_col.set_width_request(250);
        right_col.set_valign(gtk::Align::Center);

        let mem_line = make_box(false, 8, "");
        mem_line.append(&make_label("Mem", "sm-caption sm-mono", false, false, false));
        let mem_summary = make_label("—", "sm-caption sm-mono", false, false, false);
        mem_summary.set_hexpand(true);
        mem_summary.set_xalign(1.0);
        mem_line.append(&mem_summary);
        let mem_bar = StackedBarCanvas::new(7);
        right_col.append(&mem_line);
        right_col.append(&mem_bar.widget);

        let swap_line = make_box(false, 8, "");
        swap_line.append(&make_label("Swp", "sm-caption sm-mono", false, false, false));
        let swap_summary = make_label("—", "sm-caption sm-mono", false, false, false);
        swap_summary.set_hexpand(true);
        swap_summary.set_xalign(1.0);
        swap_line.append(&swap_summary);
        let swap_bar = StackedBarCanvas::new(7);
        right_col.append(&swap_line);
        right_col.append(&swap_bar.widget);

        let tasks_summary = make_label("Tasks: —", "sm-caption sm-mono", false, false, true);
        let load_summary = make_label("Load: —", "sm-caption sm-mono", false, false, true);
        let uptime_summary = make_label("Uptime: —", "sm-caption sm-mono", false, false, true);
        right_col.append(&tasks_summary);
        right_col.append(&load_summary);
        right_col.append(&uptime_summary);

        let meter_sep = gtk::Separator::new(gtk::Orientation::Vertical);
        meter_card.append(&cores_col);
        meter_card.append(&meter_sep);
        meter_card.append(&right_col);
        widget.append(&meter_card);

        // 2. Filter & control bar (2 compact rows to fit narrow windows cleanly)
        let ctrl = make_box(true, 6, "sm-proc-controls");
        let ctrl_top = make_box(false, 8, "");
        ctrl_top.set_valign(gtk::Align::Center);

        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("PID・プロセス名・コマンド・ユーザーで検索… (/)")
            .hexpand(true)
            .build();
        ctrl_top.append(&search_entry);

        let user_model = gtk::StringList::new(&["すべてのユーザー", "自分のプロセス"]);
        let user_dropdown = gtk::DropDown::builder().model(&user_model).build();
        user_dropdown.set_tooltip_text(Some("ユーザーで絞り込み"));
        ctrl_top.append(&user_dropdown);
        ctrl.append(&ctrl_top);

        let ctrl_bot = adw::WrapBox::new();
        ctrl_bot.set_child_spacing(6);
        ctrl_bot.set_line_spacing(4);
        let tree_btn = gtk::ToggleButton::with_label("ツリー");
        tree_btn.add_css_class("sm-toggle-pill");
        tree_btn.set_tooltip_text(Some("ツリー表示 (t / F5)"));
        let threads_btn = gtk::ToggleButton::with_label("スレッド");
        threads_btn.add_css_class("sm-toggle-pill");
        threads_btn.set_tooltip_text(Some("ユーザースレッドを表示 (H)"));
        let kernel_btn = gtk::ToggleButton::with_label("カーネル");
        kernel_btn.add_css_class("sm-toggle-pill");
        kernel_btn.set_tooltip_text(Some("カーネルスレッドを表示 (K)"));
        let full_btn = gtk::ToggleButton::with_label("フルパス");
        full_btn.add_css_class("sm-toggle-pill");
        full_btn.set_tooltip_text(Some("コマンドライン引数を表示 (p)"));
        ctrl_bot.append(&tree_btn);
        ctrl_bot.append(&threads_btn);
        ctrl_bot.append(&kernel_btn);
        ctrl_bot.append(&full_btn);

        let count_label = make_label("0 / 0", "sm-toolbar-pill", false, false, false);
        ctrl_bot.append(&count_label);
        ctrl.append(&ctrl_bot);
        widget.append(&ctrl);

        // 3. Virtualized ColumnView
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::builder()
            .model(&store)
            .autoselect(false)
            .can_unselect(true)
            .build();
        let column_view = gtk::ColumnView::builder()
            .model(&selection)
            .show_column_separators(false)
            .show_row_separators(true)
            .single_click_activate(false)
            .vexpand(true)
            .hexpand(true)
            .build();
        column_view.add_css_class("sm-proc-view");

        let ctx_popover = gtk::Popover::builder().has_arrow(false).build();
        ctx_popover.set_parent(&column_view);
        {
            let pop = ctx_popover.clone();
            column_view.connect_destroy(move |_| {
                pop.unparent();
            });
        }
        let ctx_box = make_box(true, 2, "sm-ctx-menu");
        ctx_popover.set_child(Some(&ctx_box));

        let proc_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .hexpand(true)
            .child(&column_view)
            .build();
        proc_scroll.add_css_class("sm-proc-frame");
        widget.append(&proc_scroll);

        // 4. Bottom action bar (scrollable button strip so narrow windows never overflow)
        let action_bar = make_box(false, 8, "sm-card sm-proc-action-bar");
        action_bar.set_valign(gtk::Align::Center);
        let selected_lbl = make_label("プロセスを選択してください", "sm-muted sm-mono", false, false, true);
        selected_lbl.set_hexpand(true);
        action_bar.append(&selected_lbl);

        let btn_inspect = gtk::Button::with_label("詳細");
        let btn_nice_dn = gtk::Button::with_label("Nice -");
        btn_nice_dn.set_tooltip_text(Some("優先度を上げる (Nice -1)"));
        let btn_nice_up = gtk::Button::with_label("Nice +");
        btn_nice_up.set_tooltip_text(Some("優先度を下げる (Nice +1)"));
        let btn_nice_dlg = gtk::Button::with_label("優先度…");
        let btn_aff = gtk::Button::with_label("CPU 割当");
        let btn_sig = gtk::Button::with_label("シグナル…");
        let btn_term = gtk::Button::with_label("終了");
        let btn_kill = gtk::Button::with_label("強制終了");
        btn_kill.add_css_class("destructive-action");

        let action_buttons = vec![
            btn_inspect.clone(),
            btn_nice_dn.clone(),
            btn_nice_up.clone(),
            btn_nice_dlg.clone(),
            btn_aff.clone(),
            btn_sig.clone(),
            btn_term.clone(),
            btn_kill.clone(),
        ];
        let btn_strip = make_box(false, 6, "");
        for b in &action_buttons {
            b.set_sensitive(false);
            btn_strip.append(b);
        }
        let btn_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(false)
            .propagate_natural_height(true)
            .child(&btn_strip)
            .build();
        action_bar.append(&btn_scroll);
        widget.append(&action_bar);

        let this = Rc::new(Self {
            widget,
            window,
            overlay,
            meter_card,
            meter_sep,
            right_col,
            ctrl_top,
            ctrl_bot,
            action_bar,
            btn_scroll,
            columns: RefCell::new(HashMap::new()),
            cores_canvas,
            mem_bar,
            mem_summary,
            swap_bar,
            swap_summary,
            tasks_summary,
            load_summary,
            uptime_summary,
            user_dropdown: user_dropdown.clone(),
            user_model,
            user_values: RefCell::new(Vec::new()),
            syncing_users: Cell::new(false),
            count_label,
            column_view: column_view.clone(),
            store,
            selection: selection.clone(),
            proc_scroll,
            ctx_popover,
            opts: RefCell::new(ProcessViewOptions::default()),
            show_full_cmdline: Cell::new(false),
            current_uid,
            last_snapshot: RefCell::new(None),
            displayed_rows: RefCell::new(Vec::new()),
            selected_pid: Cell::new(None),
            syncing_list: Cell::new(false),
            syncing_sort: Cell::new(false),
            selected_lbl,
            action_buttons,
            on_toggle_pause: RefCell::new(None),
            on_request_refresh: RefCell::new(None),
        });

        // Build columns
        this.build_columns(&ctx_box);

        // Populate context menu
        this.build_context_menu(&ctx_box);

        // Selection changed
        {
            let t = this.clone();
            selection.connect_selection_changed(move |sel, _, _| {
                if t.syncing_list.get() {
                    return;
                }
                let pid = sel
                    .selected_item()
                    .and_downcast::<glib::BoxedAnyObject>()
                    .map(|obj| obj.borrow::<RowObjectData>().row.info.pid);
                t.selected_pid.set(pid);
                t.update_action_bar();
            });
        }

        // Double-click / Enter row activation opens Inspector
        {
            let t = this.clone();
            column_view.connect_activate(move |_, pos| {
                if let Some(info) = t.process_at_pos(pos as usize) {
                    t.open_inspector(&info);
                }
            });
        }

        // Sorter listener drives Rust sorting (including sibling sort in tree view)
        if let Some(sorter) = column_view.sorter() {
            let t = this.clone();
            sorter.connect_changed(move |s, _| {
                if t.syncing_sort.get() {
                    return;
                }
                if let Some(cvs) = s.downcast_ref::<gtk::ColumnViewSorter>() {
                    if let Some(col) = cvs.primary_sort_column() {
                        if let Some(field) = sort_field_from_col_id(col.id().as_deref()) {
                            let dir = match cvs.primary_sort_order() {
                                gtk::SortType::Ascending => SortDir::Asc,
                                _ => SortDir::Desc,
                            };
                            {
                                let mut opts = t.opts.borrow_mut();
                                opts.sort_field = field;
                                opts.sort_dir = dir;
                            }
                            t.rebuild_rows();
                        }
                    }
                }
            });
        }

        // Controls
        {
            let t = this.clone();
            search_entry.connect_search_changed(move |e| {
                t.opts.borrow_mut().search = e.text().to_string();
                t.rebuild_rows();
            });
        }
        {
            let t = this.clone();
            user_dropdown.connect_selected_notify(move |dd| {
                if t.syncing_users.get() {
                    return;
                }
                let idx = dd.selected();
                let filter = if idx == 0 {
                    UserFilter::All
                } else if idx == 1 {
                    UserFilter::Mine(t.current_uid)
                } else {
                    t.user_values
                        .borrow()
                        .get((idx - 2) as usize)
                        .cloned()
                        .map(UserFilter::Named)
                        .unwrap_or(UserFilter::All)
                };
                t.opts.borrow_mut().user_filter = filter;
                t.rebuild_rows();
            });
        }
        {
            let t = this.clone();
            tree_btn.connect_toggled(move |b| {
                t.opts.borrow_mut().tree_view = b.is_active();
                t.rebuild_rows();
            });
        }
        {
            let t = this.clone();
            threads_btn.connect_toggled(move |b| {
                t.opts.borrow_mut().show_user_threads = b.is_active();
                t.request_refresh();
                t.rebuild_rows();
            });
        }
        {
            let t = this.clone();
            kernel_btn.connect_toggled(move |b| {
                t.opts.borrow_mut().show_kernel_threads = b.is_active();
                t.rebuild_rows();
            });
        }
        {
            let t = this.clone();
            full_btn.connect_toggled(move |b| {
                t.show_full_cmdline.set(b.is_active());
                t.rebuild_rows();
            });
        }

        // Bottom action bar handlers
        {
            let t = this.clone();
            btn_inspect.connect_clicked(move |_| {
                if let Some(p) = t.selected_process() {
                    t.open_inspector(&p);
                }
            });
        }
        {
            let t = this.clone();
            btn_nice_dn.connect_clicked(move |_| t.nudge_nice(-1));
        }
        {
            let t = this.clone();
            btn_nice_up.connect_clicked(move |_| t.nudge_nice(1));
        }
        {
            let t = this.clone();
            btn_nice_dlg.connect_clicked(move |_| {
                if let Some(p) = t.selected_process() {
                    show_nice_dialog(&t.window, &t.overlay, &p, t.refresh_cb());
                }
            });
        }
        {
            let t = this.clone();
            btn_aff.connect_clicked(move |_| {
                if let Some(p) = t.selected_process() {
                    let ncpu = t.num_cpus();
                    show_affinity_dialog(&t.window, &t.overlay, &p, ncpu, t.refresh_cb());
                }
            });
        }
        {
            let t = this.clone();
            btn_sig.connect_clicked(move |_| {
                if let Some(p) = t.selected_process() {
                    show_signal_dialog(&t.window, &t.overlay, &p, t.refresh_cb());
                }
            });
        }
        {
            let t = this.clone();
            btn_term.connect_clicked(move |_| {
                if let Some(p) = t.selected_process() {
                    confirm_and_send_signal(
                        &t.window,
                        &t.overlay,
                        &p,
                        libc::SIGTERM,
                        "SIGTERM",
                        false,
                        t.refresh_cb(),
                    );
                }
            });
        }
        {
            let t = this.clone();
            btn_kill.connect_clicked(move |_| {
                if let Some(p) = t.selected_process() {
                    confirm_and_send_signal(
                        &t.window,
                        &t.overlay,
                        &p,
                        libc::SIGKILL,
                        "SIGKILL",
                        true,
                        t.refresh_cb(),
                    );
                }
            });
        }

        // Keyboard shortcuts
        let key_ctrl = gtk::EventControllerKey::new();
        {
            let t = this.clone();
            let tb = tree_btn;
            let thb = threads_btn;
            let kb = kernel_btn;
            let fb = full_btn;
            let se = search_entry;
            key_ctrl.connect_key_pressed(move |_, key, _, state| {
                use gtk::gdk::Key;
                let ctrl_held = state.contains(gtk::gdk::ModifierType::CONTROL_MASK);
                if ctrl_held && (key == Key::f || key == Key::F) {
                    se.grab_focus();
                    return glib::Propagation::Stop;
                }
                if key == Key::Escape {
                    if !se.text().is_empty() {
                        se.set_text("");
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
                if key == Key::F5 {
                    tb.set_active(!tb.is_active());
                    return glib::Propagation::Stop;
                }
                if key == Key::F9 || key == Key::Delete {
                    if let Some(p) = t.selected_process() {
                        show_signal_dialog(&t.window, &t.overlay, &p, t.refresh_cb());
                        return glib::Propagation::Stop;
                    }
                }
                // Don't hijack single-letter typing while focus is inside an editable input
                let in_editable = gtk::prelude::GtkWindowExt::focus(&t.window)
                    .is_some_and(|w| w.is::<gtk::Editable>() || w.is::<gtk::Text>());
                if in_editable || ctrl_held {
                    return glib::Propagation::Proceed;
                }
                match key {
                    Key::slash => {
                        se.grab_focus();
                        glib::Propagation::Stop
                    }
                    Key::t => {
                        tb.set_active(!tb.is_active());
                        glib::Propagation::Stop
                    }
                    Key::H => {
                        thb.set_active(!thb.is_active());
                        glib::Propagation::Stop
                    }
                    Key::K => {
                        kb.set_active(!kb.is_active());
                        glib::Propagation::Stop
                    }
                    Key::p => {
                        fb.set_active(!fb.is_active());
                        glib::Propagation::Stop
                    }
                    Key::space => {
                        if let Some(ref cb) = *t.on_toggle_pause.borrow() {
                            cb();
                            return glib::Propagation::Stop;
                        }
                        glib::Propagation::Proceed
                    }
                    Key::Return => {
                        if let Some(p) = t.selected_process() {
                            t.open_inspector(&p);
                            return glib::Propagation::Stop;
                        }
                        glib::Propagation::Proceed
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
        }
        this.widget.add_controller(key_ctrl);

        this
    }

    pub fn apply_layout(&self, state: LayoutState) {
        self.widget
            .set_spacing(scaled_spacing(10, state.scale, 6));
        self.cores_canvas.set_scale(state.scale);
        self.mem_bar.set_scale(state.scale);
        self.swap_bar.set_scale(state.scale);

        let max_cores_h = if state.win_height < 480 {
            66
        } else if state.win_height < 600 {
            96
        } else {
            150
        };
        self.cores_canvas.set_max_height(max_cores_h);

        let stacked_meter = state.content_width < 660;
        self.meter_card.set_orientation(if stacked_meter {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        self.meter_card
            .set_spacing(scaled_spacing(16, state.scale, 8));
        self.meter_sep.set_orientation(if stacked_meter {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        });
        if stacked_meter {
            self.right_col.set_width_request(-1);
            self.right_col.set_hexpand(true);
        } else {
            self.right_col
                .set_width_request(scaled_i32(250, state.scale, 195));
            self.right_col.set_hexpand(false);
        }

        let show_extra_summary = state.win_height >= 460;
        self.load_summary.set_visible(show_extra_summary);
        self.uptime_summary.set_visible(show_extra_summary);

        let stacked_ctrl = state.content_width < 460;
        self.ctrl_top.set_orientation(if stacked_ctrl {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        self.ctrl_top
            .set_spacing(scaled_spacing(8, state.scale, 5));
        self.ctrl_bot
            .set_child_spacing(scaled_spacing(6, state.scale, 4));
        self.ctrl_bot
            .set_line_spacing(scaled_spacing(4, state.scale, 3));

        let wide_action = state.content_width >= 960;
        self.action_bar.set_orientation(if wide_action {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        });
        self.action_bar
            .set_spacing(scaled_spacing(8, state.scale, 5));
        self.btn_scroll.set_propagate_natural_width(wide_action);
        self.btn_scroll.set_hexpand(!wide_action);

        let cols = self.columns.borrow();
        for spec in column_layout_for_width(state.content_width, state.scale) {
            if let Some(col) = cols.get(spec.id) {
                col.set_visible(spec.visible);
                col.set_fixed_width(spec.fixed_width);
            }
        }
    }

    pub fn set_callbacks(&self, on_toggle_pause: Rc<dyn Fn()>, on_request_refresh: Rc<dyn Fn()>) {
        *self.on_toggle_pause.borrow_mut() = Some(on_toggle_pause);
        *self.on_request_refresh.borrow_mut() = Some(on_request_refresh);
    }

    pub fn include_user_threads(&self) -> bool {
        self.opts.borrow().show_user_threads
    }

    fn request_refresh(&self) {
        if let Some(ref cb) = *self.on_request_refresh.borrow() {
            cb();
        }
    }

    fn refresh_cb(self: &Rc<Self>) -> Rc<dyn Fn()> {
        let t = self.clone();
        Rc::new(move || t.request_refresh())
    }

    fn num_cpus(&self) -> usize {
        self.last_snapshot
            .borrow()
            .as_ref()
            .map_or(1, |s| s.num_cpus)
    }

    fn clk_tck(&self) -> u64 {
        self.last_snapshot
            .borrow()
            .as_ref()
            .map_or(100, |s| s.clk_tck)
    }

    fn process_at_pos(&self, pos: usize) -> Option<ProcessInfo> {
        self.displayed_rows
            .borrow()
            .get(pos)
            .map(|r| r.info.clone())
    }

    fn selected_process(&self) -> Option<ProcessInfo> {
        let pid = self.selected_pid.get()?;
        self.displayed_rows
            .borrow()
            .iter()
            .find(|r| r.info.pid == pid)
            .map(|r| r.info.clone())
    }

    fn open_inspector(self: &Rc<Self>, info: &ProcessInfo) {
        show_inspector_dialog(
            &self.window,
            &self.overlay,
            info,
            self.clk_tck(),
            self.num_cpus(),
            self.refresh_cb(),
        );
    }

    fn nudge_nice(self: &Rc<Self>, delta: i64) {
        let Some(p) = self.selected_process() else {
            return;
        };
        let target = (p.nice + delta).clamp(-20, 19) as i32;
        let res = set_nice(p.pid, target);
        let ok = format!("{} (PID {}) の Nice 値を {target} に変更しました", p.comm, p.pid);
        let prompt = format!(
            "pkexec (renice) を使用して PID {} の Nice 値を {target} に変更しますか？",
            p.pid
        );
        let pid = p.pid;
        handle_action_result(
            &self.window,
            &self.overlay,
            res,
            &ok,
            &prompt,
            move || set_nice_elevated(pid, target),
            self.refresh_cb(),
        );
    }

    fn attach_context_gesture(self: &Rc<Self>, widget: &impl IsA<gtk::Widget>, item_rc: &Rc<RefCell<Option<i32>>>) {
        let click = gtk::GestureClick::builder().button(3).build();
        let t = self.clone();
        let pid_ref = item_rc.clone();
        let w_weak = widget.as_ref().downgrade();
        click.connect_pressed(move |_, _, x, y| {
            let Some(pid) = *pid_ref.borrow() else {
                return;
            };
            t.select_pid(pid);
            let Some(w) = w_weak.upgrade() else {
                return;
            };
            if let Some(pt) = w.compute_point(&t.column_view, &gtk::graphene::Point::new(x as f32, y as f32)) {
                t.ctx_popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
                    pt.x() as i32,
                    pt.y() as i32,
                    1,
                    1,
                )));
            }
            t.ctx_popover.popup();
        });
        widget.add_controller(click);
    }

    fn select_pid(&self, pid: i32) {
        self.selected_pid.set(Some(pid));
        if let Some(idx) = self.displayed_rows.borrow().iter().position(|r| r.info.pid == pid) {
            self.selection.set_selected(idx as u32);
        }
        self.update_action_bar();
    }

    fn build_context_menu(self: &Rc<Self>, container: &gtk::Box) {
        let add_item = |label: &str, destructive: bool, action: Box<dyn Fn()>| {
            let btn = gtk::Button::with_label(label);
            btn.add_css_class("flat");
            btn.add_css_class("sm-ctx-item");
            if destructive {
                btn.add_css_class("sm-ctx-destructive");
            }
            if let Some(lbl) = btn.child().and_downcast::<gtk::Label>() {
                lbl.set_xalign(0.0);
            }
            let pop = self.ctx_popover.clone();
            btn.connect_clicked(move |_| {
                pop.popdown();
                action();
            });
            container.append(&btn);
        };

        {
            let t = self.clone();
            add_item("詳細を表示…", false, Box::new(move || {
                if let Some(p) = t.selected_process() {
                    t.open_inspector(&p);
                }
            }));
        }
        container.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        {
            let t = self.clone();
            add_item("終了 (SIGTERM)", false, Box::new(move || {
                if let Some(p) = t.selected_process() {
                    confirm_and_send_signal(&t.window, &t.overlay, &p, libc::SIGTERM, "SIGTERM", false, t.refresh_cb());
                }
            }));
        }
        {
            let t = self.clone();
            add_item("強制終了 (SIGKILL)", true, Box::new(move || {
                if let Some(p) = t.selected_process() {
                    confirm_and_send_signal(&t.window, &t.overlay, &p, libc::SIGKILL, "SIGKILL", true, t.refresh_cb());
                }
            }));
        }
        {
            let t = self.clone();
            add_item("シグナルを送信…", false, Box::new(move || {
                if let Some(p) = t.selected_process() {
                    show_signal_dialog(&t.window, &t.overlay, &p, t.refresh_cb());
                }
            }));
        }
        container.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        {
            let t = self.clone();
            add_item("優先度 (Nice) を変更…", false, Box::new(move || {
                if let Some(p) = t.selected_process() {
                    show_nice_dialog(&t.window, &t.overlay, &p, t.refresh_cb());
                }
            }));
        }
        {
            let t = self.clone();
            add_item("CPU アフィニティ…", false, Box::new(move || {
                if let Some(p) = t.selected_process() {
                    let n = t.num_cpus();
                    show_affinity_dialog(&t.window, &t.overlay, &p, n, t.refresh_cb());
                }
            }));
        }
        container.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        {
            let t = self.clone();
            add_item("PID をコピー", false, Box::new(move || {
                if let Some(pid) = t.selected_pid.get() {
                    if let Some(disp) = gtk::gdk::Display::default() {
                        disp.clipboard().set_text(&pid.to_string());
                        show_toast(&t.overlay, &format!("PID {pid} をコピーしました"));
                    }
                }
            }));
        }
    }

    fn build_columns(self: &Rc<Self>, _ctx_box: &gtk::Box) {
        let make_text_col = |id: &'static str,
                             title: &'static str,
                             width: i32,
                             xalign: f32,
                             mono: bool,
                             formatter: fn(&RowObjectData) -> String|
         -> gtk::ColumnViewColumn {
            let factory = gtk::SignalListItemFactory::new();
            let this = self.clone();
            factory.connect_setup(move |_, obj| {
                let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                let lbl = gtk::Label::new(None);
                lbl.set_xalign(xalign);
                lbl.set_ellipsize(EllipsizeMode::End);
                lbl.add_css_class("sm-proc-cell");
                if mono {
                    lbl.add_css_class("sm-mono");
                }
                let pid_slot = Rc::new(RefCell::new(None));
                unsafe { lbl.set_data("pid-slot", pid_slot.clone()) };
                this.attach_context_gesture(&lbl, &pid_slot);
                item.set_child(Some(&lbl));
            });
            factory.connect_bind(move |_, obj| {
                let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                let Some(lbl) = item.child().and_downcast::<gtk::Label>() else {
                    return;
                };
                let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let data = boxed.borrow::<RowObjectData>();
                lbl.set_label(&formatter(&data));
                if id == "state" {
                    for c in ["sm-state-r", "sm-state-s", "sm-state-d", "sm-state-z", "sm-state-t", "sm-state-other"] {
                        lbl.remove_css_class(c);
                    }
                    lbl.add_css_class(state_css_class(data.row.info.state));
                    lbl.set_tooltip_text(Some(state_description(data.row.info.state)));
                }
                if let Some(slot) = unsafe { lbl.data::<Rc<RefCell<Option<i32>>>>("pid-slot") } {
                    *unsafe { slot.as_ref() }.borrow_mut() = Some(data.row.info.pid);
                }
            });
            let sorter = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
            let col = gtk::ColumnViewColumn::builder()
                .id(id)
                .title(title)
                .factory(&factory)
                .sorter(&sorter)
                .fixed_width(width)
                .resizable(true)
                .build();
            col
        };

        let make_bar_col = |id: &'static str, title: &'static str, is_cpu: bool| -> gtk::ColumnViewColumn {
            let factory = gtk::SignalListItemFactory::new();
            let this = self.clone();
            factory.connect_setup(move |_, obj| {
                let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                let bx = make_box(false, 6, "sm-proc-cell");
                bx.set_valign(gtk::Align::Center);
                let bar = gtk::ProgressBar::new();
                bar.add_css_class("sm-mini-bar");
                bar.set_hexpand(true);
                bar.set_size_request(14, -1);
                bar.set_valign(gtk::Align::Center);
                let lbl = make_label("", "sm-mono", false, false, false);
                lbl.set_xalign(1.0);
                lbl.set_width_chars(5);
                bx.append(&bar);
                bx.append(&lbl);
                let pid_slot = Rc::new(RefCell::new(None));
                unsafe { bx.set_data("pid-slot", pid_slot.clone()) };
                unsafe { bx.set_data("bar", bar) };
                unsafe { bx.set_data("lbl", lbl) };
                this.attach_context_gesture(&bx, &pid_slot);
                item.set_child(Some(&bx));
            });
            factory.connect_bind(move |_, obj| {
                let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                let Some(bx) = item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let data = boxed.borrow::<RowObjectData>();
                let pct = if is_cpu {
                    data.row.info.cpu_percent
                } else {
                    data.row.info.mem_percent
                };
                if let Some(bar_ptr) = unsafe { bx.data::<gtk::ProgressBar>("bar") } {
                    let bar = unsafe { bar_ptr.as_ref() };
                    bar.set_fraction((pct / 100.0).clamp(0.0, 1.0));
                    for c in ["hot", "warm", "mem"] {
                        bar.remove_css_class(c);
                    }
                    if is_cpu {
                        if pct >= 80.0 {
                            bar.add_css_class("hot");
                        } else if pct >= 35.0 {
                            bar.add_css_class("warm");
                        }
                    } else {
                        bar.add_css_class("mem");
                    }
                }
                if let Some(lbl_ptr) = unsafe { bx.data::<gtk::Label>("lbl") } {
                    let lbl = unsafe { lbl_ptr.as_ref() };
                    lbl.set_label(&format!("{pct:.1}%"));
                }
                if let Some(slot) = unsafe { bx.data::<Rc<RefCell<Option<i32>>>>("pid-slot") } {
                    *unsafe { slot.as_ref() }.borrow_mut() = Some(data.row.info.pid);
                }
            });
            let sorter = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
            gtk::ColumnViewColumn::builder()
                .id(id)
                .title(title)
                .factory(&factory)
                .sorter(&sorter)
                .fixed_width(100)
                .resizable(true)
                .build()
        };

        let make_cmd_col = || -> gtk::ColumnViewColumn {
            let factory = gtk::SignalListItemFactory::new();
            let this_setup = self.clone();
            factory.connect_setup(move |_, obj| {
                let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                let bx = make_box(false, 4, "sm-proc-cell");
                bx.set_valign(gtk::Align::Center);
                let tree_lbl = make_label("", "sm-mono sm-tree-prefix", false, false, false);
                let toggle_btn = gtk::Button::with_label("▾");
                toggle_btn.add_css_class("flat");
                toggle_btn.add_css_class("sm-tree-toggle");
                let cmd_lbl = gtk::Label::new(None);
                cmd_lbl.set_xalign(0.0);
                cmd_lbl.set_ellipsize(EllipsizeMode::End);
                cmd_lbl.set_hexpand(true);
                bx.append(&tree_lbl);
                bx.append(&toggle_btn);
                bx.append(&cmd_lbl);

                let pid_slot: Rc<RefCell<Option<i32>>> = Rc::new(RefCell::new(None));
                {
                    let t = this_setup.clone();
                    let slot = pid_slot.clone();
                    toggle_btn.connect_clicked(move |_| {
                        if let Some(pid) = *slot.borrow() {
                            {
                                let mut opts = t.opts.borrow_mut();
                                if !opts.collapsed_pids.remove(&pid) {
                                    opts.collapsed_pids.insert(pid);
                                }
                            }
                            t.rebuild_rows();
                        }
                    });
                }
                unsafe { bx.set_data("pid-slot", pid_slot.clone()) };
                unsafe { bx.set_data("tree-lbl", tree_lbl) };
                unsafe { bx.set_data("toggle-btn", toggle_btn) };
                unsafe { bx.set_data("cmd-lbl", cmd_lbl) };
                this_setup.attach_context_gesture(&bx, &pid_slot);
                item.set_child(Some(&bx));
            });
            factory.connect_bind(move |_, obj| {
                let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
                let Some(bx) = item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                let Some(boxed) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let data = boxed.borrow::<RowObjectData>();
                let r = &data.row;
                let p = &r.info;
                if let Some(tl) = unsafe { bx.data::<gtk::Label>("tree-lbl") } {
                    let tl = unsafe { tl.as_ref() };
                    tl.set_visible(data.tree_view && !r.tree_prefix.is_empty());
                    tl.set_label(&r.tree_prefix);
                }
                if let Some(tb) = unsafe { bx.data::<gtk::Button>("toggle-btn") } {
                    let tb = unsafe { tb.as_ref() };
                    tb.set_visible(data.tree_view && r.has_children);
                    tb.set_label(if r.is_collapsed { "▸" } else { "▾" });
                }
                if let Some(cl) = unsafe { bx.data::<gtk::Label>("cmd-lbl") } {
                    let cl = unsafe { cl.as_ref() };
                    let name_esc = escape_markup(&p.comm);
                    let markup = if p.is_thread {
                        format!("<span alpha=\"80%\">{}</span>", escape_markup(&p.cmdline))
                    } else if p.is_kernel {
                        format!("<span alpha=\"65%\">[{}]</span>", name_esc)
                    } else if data.show_full_cmdline && !p.cmdline.is_empty() && p.cmdline != p.comm {
                        let args = p
                            .cmdline
                            .strip_prefix(&p.comm)
                            .unwrap_or(&p.cmdline);
                        if args == p.cmdline {
                            format!("<b>{name_esc}</b> <span alpha=\"62%\">{}</span>", escape_markup(args))
                        } else {
                            format!("<b>{name_esc}</b><span alpha=\"62%\">{}</span>", escape_markup(args))
                        }
                    } else {
                        format!("<b>{name_esc}</b>")
                    };
                    let final_markup = if data.tree_view && !r.is_match {
                        format!("<span alpha=\"52%\">{markup}</span>")
                    } else {
                        markup
                    };
                    cl.set_markup(&final_markup);
                    cl.set_tooltip_text(Some(&p.cmdline));
                }
                if let Some(slot) = unsafe { bx.data::<Rc<RefCell<Option<i32>>>>("pid-slot") } {
                    *unsafe { slot.as_ref() }.borrow_mut() = Some(p.pid);
                }
            });
            let sorter = gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal);
            gtk::ColumnViewColumn::builder()
                .id("command")
                .title("COMMAND")
                .factory(&factory)
                .sorter(&sorter)
                .expand(true)
                .resizable(true)
                .build()
        };

        let col_pid = make_text_col("pid", "PID", 70, 1.0, true, |d| d.row.info.pid.to_string());
        let col_user = make_text_col("user", "USER", 84, 0.0, false, |d| d.row.info.user.clone());
        let col_ni = make_text_col("ni", "NI", 42, 1.0, true, |d| d.row.info.nice.to_string());
        let col_state = make_text_col("state", "S", 34, 0.5, true, |d| d.row.info.state.to_string());
        let cpu_col = make_bar_col("cpu", "CPU%", true);
        let mem_col = make_bar_col("mem", "MEM%", false);
        let col_res = make_text_col("res", "RES", 66, 1.0, true, |d| format_bytes_compact(d.row.info.rss_bytes));
        let col_virt = make_text_col("virt", "VIRT", 66, 1.0, true, |d| format_bytes_compact(d.row.info.vsize_bytes));
        let col_shr = make_text_col("shr", "SHR", 62, 1.0, true, |d| format_bytes_compact(d.row.info.shr_bytes));
        let col_time = make_text_col("time", "TIME+", 80, 1.0, true, |d| format_cpu_time(d.row.info.time_ticks, d.clk_tck));

        {
            let mut map = self.columns.borrow_mut();
            map.insert("pid", col_pid.clone());
            map.insert("user", col_user.clone());
            map.insert("ni", col_ni.clone());
            map.insert("state", col_state.clone());
            map.insert("cpu", cpu_col.clone());
            map.insert("mem", mem_col.clone());
            map.insert("res", col_res.clone());
            map.insert("virt", col_virt.clone());
            map.insert("shr", col_shr.clone());
            map.insert("time", col_time.clone());
        }

        self.column_view.append_column(&col_pid);
        self.column_view.append_column(&col_user);
        self.column_view.append_column(&col_ni);
        self.column_view.append_column(&col_state);
        self.column_view.append_column(&cpu_col);
        self.column_view.append_column(&mem_col);
        self.column_view.append_column(&col_res);
        self.column_view.append_column(&col_virt);
        self.column_view.append_column(&col_shr);
        self.column_view.append_column(&col_time);
        self.column_view.append_column(&make_cmd_col());

        self.syncing_sort.set(true);
        self.column_view.sort_by_column(Some(&cpu_col), gtk::SortType::Descending);
        self.syncing_sort.set(false);
    }

    pub fn update(&self, snap: &HtopSnapshot) {
        let pal = HtopPalette::current();
        self.cores_canvas.set_data(&snap.cpu);

        let m = &snap.memory;
        if m.total > 0 {
            let tf = m.total as f64;
            self.mem_bar.set_segments(vec![
                BarSegment { frac: m.anon_used as f64 / tf, rgb: pal.mem_used },
                BarSegment { frac: m.buffers as f64 / tf, rgb: pal.mem_buf },
                BarSegment { frac: m.shared as f64 / tf, rgb: pal.mem_shared },
                BarSegment { frac: m.cache as f64 / tf, rgb: pal.mem_cache },
            ]);
            self.mem_summary.set_label(&format!(
                "{} / {}",
                format_bytes_compact(m.used),
                format_bytes_compact(m.total)
            ));
        } else {
            self.mem_bar.set_segments(Vec::new());
            self.mem_summary.set_label("—");
        }

        if m.swap_total > 0 {
            let sf = m.swap_total as f64;
            self.swap_bar.set_segments(vec![
                BarSegment { frac: m.swap_used as f64 / sf, rgb: pal.swap_used },
                BarSegment { frac: m.swap_cached as f64 / sf, rgb: pal.swap_cached },
            ]);
            self.swap_summary.set_label(&format!(
                "{} / {}",
                format_bytes_compact(m.swap_used),
                format_bytes_compact(m.swap_total)
            ));
        } else {
            self.swap_bar.set_segments(Vec::new());
            self.swap_summary.set_label("なし");
        }

        let s = &snap.summary;
        self.tasks_summary.set_label(&format!(
            "Tasks: {}, {} thr, {} kthr; {} run",
            s.total_processes, s.user_threads, s.kernel_threads, s.running_processes
        ));
        self.load_summary.set_label(&format!(
            "Load: {:.2}  {:.2}  {:.2}",
            s.load_1, s.load_5, s.load_15
        ));
        self.uptime_summary
            .set_label(&format!("Uptime: {}", format_uptime(s.uptime_secs)));

        // Sync active users in dropdown without disrupting current selection
        let users = collect_sorted_users(&snap.processes);
        if *self.user_values.borrow() != users {
            self.syncing_users.set(true);
            let cur_filter = self.opts.borrow().user_filter.clone();
            let old_n = self.user_model.n_items();
            if old_n > 2 {
                self.user_model.splice(2, old_n - 2, &[]);
            }
            let refs: Vec<&str> = users.iter().map(String::as_str).collect();
            self.user_model.splice(2, 0, &refs);
            let target_idx = match cur_filter {
                UserFilter::All => 0,
                UserFilter::Mine(_) => 1,
                UserFilter::Named(ref name) => users
                    .iter()
                    .position(|u| u == name)
                    .map_or(0, |i| (i + 2) as u32),
            };
            self.user_dropdown.set_selected(target_idx);
            *self.user_values.borrow_mut() = users;
            self.syncing_users.set(false);
        }

        *self.last_snapshot.borrow_mut() = Some(snap.clone());
        self.rebuild_rows();
    }

    fn rebuild_rows(&self) {
        let snap_ref = self.last_snapshot.borrow();
        let Some(ref snap) = *snap_ref else {
            return;
        };
        let opts = self.opts.borrow().clone();
        let rows = build_display_rows(&snap.processes, &opts);
        let total_visible_kind = if opts.show_kernel_threads {
            snap.processes.len()
        } else {
            snap.processes.iter().filter(|p| !p.is_kernel).count()
        };
        self.count_label
            .set_label(&format!("表示 {} / 全 {}", rows.len(), total_visible_kind));

        let show_full = self.show_full_cmdline.get();
        let tree_view = opts.tree_view;
        let clk_tck = snap.clk_tck;
        let objects: Vec<glib::BoxedAnyObject> = rows
            .iter()
            .map(|r| {
                glib::BoxedAnyObject::new(RowObjectData {
                    row: r.clone(),
                    clk_tck,
                    show_full_cmdline: show_full,
                    tree_view,
                })
            })
            .collect();

        let prev_pid = self.selected_pid.get();
        let vadj = self.proc_scroll.vadjustment();
        let saved_scroll = vadj.value();

        self.syncing_list.set(true);
        self.store.splice(0, self.store.n_items(), &objects);
        let restored_pos = prev_pid.and_then(|pid| rows.iter().position(|r| r.info.pid == pid));
        match restored_pos {
            Some(idx) => self.selection.set_selected(idx as u32),
            None => self.selection.set_selected(gtk::INVALID_LIST_POSITION),
        }
        *self.displayed_rows.borrow_mut() = rows;
        self.syncing_list.set(false);

        if saved_scroll > 0.0 {
            let vadj_c = vadj;
            glib::idle_add_local_once(move || {
                let max_val = (vadj_c.upper() - vadj_c.page_size()).max(0.0);
                vadj_c.set_value(saved_scroll.min(max_val));
            });
        }
        self.update_action_bar();
    }

    fn update_action_bar(&self) {
        let sel = self.selected_process();
        match sel {
            Some(p) => {
                self.selected_lbl
                    .set_label(&format!("PID {} · {} ({}, NI {})", p.pid, p.comm, p.user, p.nice));
                for b in &self.action_buttons {
                    b.set_sensitive(true);
                }
            }
            None => {
                self.selected_lbl.set_label("プロセスを選択してください");
                for b in &self.action_buttons {
                    b.set_sensitive(false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scale::compute_scale;

    #[test]
    fn process_columns_leave_command_room_across_widths() {
        for width in [360i32, 420, 480, 540, 640, 780, 920, 1120] {
            let scale = compute_scale(width, 740);
            let specs = column_layout_for_width(width, scale);
            let visible_sum: i32 = specs
                .iter()
                .filter(|c| c.visible)
                .map(|c| c.fixed_width)
                .sum();
            assert!(
                specs.iter().any(|c| c.id == "pid" && c.visible)
                    && specs.iter().any(|c| c.id == "cpu" && c.visible)
                    && specs.iter().any(|c| c.id == "mem" && c.visible),
                "core columns missing at width {width}"
            );
            assert!(
                visible_sum + 140 <= width,
                "not enough room for COMMAND at width={width}: visible_sum={visible_sum}"
            );
        }
    }
}
