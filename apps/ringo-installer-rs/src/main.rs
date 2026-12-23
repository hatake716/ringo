//! Interactive terminal installer entrypoint for Ringo OS.

mod banner;
mod i18n;
mod model;
mod sp_presets;
mod system;
mod term;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use banner::{render_banner, supports_truecolor};
use i18n::Text;
use model::{
    BootMode, COMMON_TIMEZONES_EN, COMMON_TIMEZONES_JA, DiskLayout, InstallAnswers,
    InstallTargetMode, KeyboardLayout, Language, PartitionTable, PartitionTarget, REGIONS,
    SpModeChoice, default_region_for_timezone, validate_admin_name, validate_username,
};
use system::{
    apply_console_keymap, check_internet, connect_wifi, detect_boot_mode, detect_gpu_hint,
    discover_all_esps, discover_disks, eligible_free_targets, execute_install,
    inspect_disk_layout, list_all_timezones, scan_wifi_ssids,
};
use term::{PromptOutcome, Screen, terminal_width};

/// Special exit codes recognized by `ringo-installer-session` to restart `cage`
/// with the selected XKB keyboard layout seamlessly.
const EXIT_RELAUNCH_JP: u8 = 42;
const EXIT_RELAUNCH_US: u8 = 43;

const TOTAL_QA_STEPS: usize = 8;

struct CliArgs {
    dry_run: bool,
    preview_banner: bool,
    flake_src: PathBuf,
    state_file: PathBuf,
    live_xkb_layout: Option<String>,
}

fn parse_args() -> Result<CliArgs, ExitCode> {
    let mut dry_run = false;
    let mut preview_banner = false;
    let mut flake_src = PathBuf::from("/etc/ringo-installer/flake-src");
    let mut state_file = PathBuf::from("/run/ringo-installer/state.env");
    let live_xkb_layout = env::var("RINGO_LIVE_XKB_LAYOUT").ok();

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "ringo-installer {}\n\nUsage: ringo-installer [OPTIONS]\n  --dry-run             Run interactive Q&A without touching disks\n  --preview-banner      Print the top Ringo banner and exit\n  --flake-src <PATH>    Path to Ringo flake source directory\n  --state-file <PATH>   Path to resume state file for live keymap switching\n  --version             Show version",
                    env!("CARGO_PKG_VERSION")
                );
                return Err(ExitCode::SUCCESS);
            }
            "--version" => {
                println!("ringo-installer {}", env!("CARGO_PKG_VERSION"));
                return Err(ExitCode::SUCCESS);
            }
            "--dry-run" => dry_run = true,
            "--preview-banner" => preview_banner = true,
            "--flake-src" => {
                let p = args.next().ok_or_else(|| {
                    eprintln!("--flake-src requires a path");
                    ExitCode::from(2)
                })?;
                flake_src = PathBuf::from(p);
            }
            "--state-file" => {
                let p = args.next().ok_or_else(|| {
                    eprintln!("--state-file requires a path");
                    ExitCode::from(2)
                })?;
                state_file = PathBuf::from(p);
            }
            other => {
                eprintln!("ringo-installer: unknown option '{other}'");
                return Err(ExitCode::from(2));
            }
        }
    }

    Ok(CliArgs {
        dry_run,
        preview_banner,
        flake_src,
        state_file,
        live_xkb_layout,
    })
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(code) => return code,
    };

    if cli.preview_banner {
        let w = terminal_width();
        print!(
            "{}",
            render_banner(
                w,
                Some((1, TOTAL_QA_STEPS)),
                "Ringo OS ターミナルインストーラー",
                supports_truecolor()
            )
        );
        return ExitCode::SUCCESS;
    }

    // Signal session wrapper that ringo-installer launched cleanly inside cage/terminal
    if let Some(parent) = cli.state_file.parent() {
        let _ = fs::create_dir_all(parent);
        let _ = fs::write(parent.join("started"), b"1\n");
    }

    let screen = Screen::new();
    let mut answers = InstallAnswers::default();
    answers.boot_mode = detect_boot_mode();
    let detected_gpu = detect_gpu_hint();

    let mut step: usize = 1;
    if let Some((lang, kb, resume_step)) = InstallAnswers::load_resume_state(&cli.state_file) {
        answers.language = lang;
        answers.keyboard = kb;
        step = resume_step.clamp(1, 9);
        let _ = fs::remove_file(&cli.state_file);
    }

    loop {
        let t = Text::new(answers.language);
        match step {
            // Step 1: 言語 (日本語 or 英語)
            1 => {
                let items = vec![
                    (
                        "日本語 (Japanese)  [ja_JP.UTF-8]".to_string(),
                        "日本語表示・Fcitx5 + Mozc 日本語入力環境でインストール".to_string(),
                    ),
                    (
                        "English  [en_US.UTF-8]".to_string(),
                        "Install with English interface (Japanese IME also available)".to_string(),
                    ),
                ];
                let default_idx = match answers.language {
                    Language::Japanese => 0,
                    Language::English => 1,
                };
                match screen.select_menu(
                    Some((1, TOTAL_QA_STEPS)),
                    "Ringo OS Installer / インストーラー",
                    "言語を選択してください / Select Language",
                    "日本語または英語を選択してください。 / Choose Japanese or English.",
                    &items,
                    default_idx,
                    false,
                    "↑/↓: 選択/Move  Enter: 決定/Select  1-2: 直接選択/Quick pick  Ctrl+C: 終了/Exit",
                ) {
                    PromptOutcome::Selected(0) => {
                        answers.language = Language::Japanese;
                        if answers.timezone == "America/New_York" {
                            answers.timezone = "Asia/Tokyo".to_string();
                        }
                        answers.keyboard = KeyboardLayout::Japanese;
                        step = 2;
                    }
                    PromptOutcome::Selected(1) => {
                        answers.language = Language::English;
                        answers.keyboard = KeyboardLayout::English;
                        step = 2;
                    }
                    PromptOutcome::Abort => return ExitCode::from(130),
                    _ => {}
                }
            }

            // Step 2: キーボード配列 (日本語 or 英語)
            2 => {
                let items = vec![
                    (t.kb_label(KeyboardLayout::Japanese).to_string(), String::new()),
                    (t.kb_label(KeyboardLayout::English).to_string(), String::new()),
                ];
                let default_idx = match answers.keyboard {
                    KeyboardLayout::Japanese => 0,
                    KeyboardLayout::English => 1,
                };
                match screen.select_menu(
                    Some((2, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    t.step_keyboard_title(),
                    t.step_keyboard_desc(),
                    &items,
                    default_idx,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(idx) => {
                        answers.keyboard = if idx == 0 {
                            KeyboardLayout::Japanese
                        } else {
                            KeyboardLayout::English
                        };
                        if !cli.dry_run {
                            apply_console_keymap(answers.keyboard);
                            if let Some(ref cur_xkb) = cli.live_xkb_layout {
                                if cur_xkb != answers.keyboard.code() {
                                    let _ = answers.save_resume_state(&cli.state_file, 3);
                                    return ExitCode::from(match answers.keyboard {
                                        KeyboardLayout::Japanese => EXIT_RELAUNCH_JP,
                                        KeyboardLayout::English => EXIT_RELAUNCH_US,
                                    });
                                }
                            }
                        }
                        step = 3;
                    }
                    PromptOutcome::Back => step = 1,
                    PromptOutcome::Abort => return ExitCode::from(130),
                }
            }

            // Step 3: タイムゾーン
            3 => {
                let presets = if t.ja() {
                    COMMON_TIMEZONES_JA
                } else {
                    COMMON_TIMEZONES_EN
                };
                let mut items: Vec<(String, String)> = presets
                    .iter()
                    .map(|(tz, label)| (format!("{tz:<22} {label}"), String::new()))
                    .collect();
                items.push((t.timezone_custom_option().to_string(), String::new()));

                let default_idx = presets
                    .iter()
                    .position(|(tz, _)| *tz == answers.timezone)
                    .unwrap_or(0);

                match screen.select_menu(
                    Some((3, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    t.step_timezone_title(),
                    t.step_timezone_desc(),
                    &items,
                    default_idx,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(idx) if idx < presets.len() => {
                        answers.timezone = presets[idx].0.to_string();
                        answers.region_code =
                            default_region_for_timezone(&answers.timezone, answers.language)
                                .to_string();
                        step = 4;
                    }
                    PromptOutcome::Selected(_) => {
                        match pick_custom_timezone(&screen, t) {
                            PromptOutcome::Selected(tz) => {
                                answers.timezone = tz;
                                answers.region_code = default_region_for_timezone(
                                    &answers.timezone,
                                    answers.language,
                                )
                                .to_string();
                                step = 4;
                            }
                            PromptOutcome::Back => {}
                            PromptOutcome::Abort => return ExitCode::from(130),
                        }
                    }
                    PromptOutcome::Back => step = 2,
                    PromptOutcome::Abort => return ExitCode::from(130),
                }
            }

            // Step 4: 地域
            4 => {
                let items: Vec<(String, String)> = REGIONS
                    .iter()
                    .map(|r| {
                        let name = if t.ja() { r.name_ja } else { r.name_en };
                        (
                            name.to_string(),
                            format!("Locale: {}  •  NTP: {}", r.locale, r.ntp_servers[0]),
                        )
                    })
                    .collect();
                let default_idx = REGIONS
                    .iter()
                    .position(|r| r.code == answers.region_code)
                    .unwrap_or(0);

                match screen.select_menu(
                    Some((4, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    t.step_region_title(),
                    t.step_region_desc(),
                    &items,
                    default_idx,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(idx) => {
                        answers.region_code = REGIONS[idx].code.to_string();
                        step = 5;
                    }
                    PromptOutcome::Back => step = 3,
                    PromptOutcome::Abort => return ExitCode::from(130),
                }
            }

            // Step 5: ユーザー名
            5 => {
                let mut err_msg: Option<&'static str> = None;
                let mut current = if answers.user_name.is_empty() {
                    "ringo".to_string()
                } else {
                    answers.user_name.clone()
                };
                loop {
                    match screen.read_text(
                        Some((5, TOTAL_QA_STEPS)),
                        t.banner_subtitle(),
                        t.step_user_title(),
                        t.step_user_desc(),
                        t.prompt_username(),
                        &current,
                        err_msg,
                        true,
                        t.input_hint(),
                    ) {
                        PromptOutcome::Selected(name) => {
                            current = name.clone();
                            match validate_username(&name, false) {
                                Ok(()) => {
                                    answers.user_name = name;
                                    step = 6;
                                    break;
                                }
                                Err(e) => {
                                    err_msg = Some(t.username_error(&e));
                                }
                            }
                        }
                        PromptOutcome::Back => {
                            step = 4;
                            break;
                        }
                        PromptOutcome::Abort => return ExitCode::from(130),
                    }
                }
            }

            // Step 6: 管理者設定 (ユーザー = 管理者なら管理者名不要) & パスワード設定
            6 => {
                let items = vec![
                    (t.admin_same_option(&answers.user_name), String::new()),
                    (t.admin_separate_option().to_string(), String::new()),
                ];
                let default_idx = if answers.user_is_admin { 0 } else { 1 };
                match screen.select_menu(
                    Some((6, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    t.step_admin_mode_title(),
                    &t.step_admin_mode_desc(&answers.user_name),
                    &items,
                    default_idx,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(0) => {
                        answers.user_is_admin = true;
                        answers.admin_name = None;
                        answers.user_password.clear();
                        match read_confirmed_password(
                            &screen,
                            t,
                            (6, TOTAL_QA_STEPS),
                            &t.step_admin_password_title(&answers.user_name, true),
                            "",
                        ) {
                            PromptOutcome::Selected(pw) => {
                                answers.admin_password = pw;
                                step = 7;
                            }
                            PromptOutcome::Back => {}
                            PromptOutcome::Abort => return ExitCode::from(130),
                        }
                    }
                    PromptOutcome::Selected(1) => {
                        answers.user_is_admin = false;
                        // 1. Standard user's login password
                        let user_pw = match read_confirmed_password(
                            &screen,
                            t,
                            (6, TOTAL_QA_STEPS),
                            &t.step_user_password_title(&answers.user_name),
                            "",
                        ) {
                            PromptOutcome::Selected(pw) => pw,
                            PromptOutcome::Back => continue,
                            PromptOutcome::Abort => return ExitCode::from(130),
                        };
                        answers.user_password = user_pw;

                        // 2. Separate administrator username
                        let mut err_msg: Option<&'static str> = None;
                        let mut current_admin = answers
                            .admin_name
                            .clone()
                            .unwrap_or_else(|| "admin".to_string());
                        let chosen_admin = loop {
                            match screen.read_text(
                                Some((6, TOTAL_QA_STEPS)),
                                t.banner_subtitle(),
                                t.step_admin_name_title(),
                                t.step_admin_name_desc(),
                                t.prompt_admin_name(),
                                &current_admin,
                                err_msg,
                                true,
                                t.input_hint(),
                            ) {
                                PromptOutcome::Selected(name) => {
                                    current_admin = name.clone();
                                    match validate_admin_name(&name, &answers.user_name) {
                                        Ok(()) => break Some(name),
                                        Err(e) => err_msg = Some(t.username_error(&e)),
                                    }
                                }
                                PromptOutcome::Back => break None,
                                PromptOutcome::Abort => return ExitCode::from(130),
                            }
                        };
                        let Some(admin_name) = chosen_admin else {
                            continue;
                        };
                        answers.admin_name = Some(admin_name.clone());

                        // 3. Administrator password
                        match read_confirmed_password(
                            &screen,
                            t,
                            (6, TOTAL_QA_STEPS),
                            &t.step_admin_password_title(&admin_name, false),
                            "",
                        ) {
                            PromptOutcome::Selected(pw) => {
                                answers.admin_password = pw;
                                step = 7;
                            }
                            PromptOutcome::Back => {}
                            PromptOutcome::Abort => return ExitCode::from(130),
                        }
                    }
                    PromptOutcome::Back => step = 5,
                    PromptOutcome::Abort => return ExitCode::from(130),
                    _ => {}
                }
            }

            // Step 7: SPモード設定 (無し・Intel・AMD・NVIDIA)
            7 => {
                let choices = [
                    SpModeChoice::None,
                    SpModeChoice::Intel,
                    SpModeChoice::Amd,
                    SpModeChoice::Nvidia,
                ];
                let items: Vec<(String, String)> = choices
                    .iter()
                    .map(|&c| {
                        let (l, d) = t.sp_option_label(c);
                        (l.to_string(), d.to_string())
                    })
                    .collect();
                let default_idx = choices
                    .iter()
                    .position(|&c| c == answers.sp_mode)
                    .unwrap_or(0);

                match screen.select_menu(
                    Some((7, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    t.step_sp_mode_title(),
                    &t.step_sp_mode_desc(detected_gpu.as_deref()),
                    &items,
                    default_idx,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(idx) => {
                        answers.sp_mode = choices[idx];
                        answers.defer_sp_online_install = false;
                        if answers.sp_mode.is_sp() && !cli.dry_run && !check_internet() {
                            match resolve_sp_network(&screen, t, &mut answers) {
                                PromptOutcome::Selected(()) => step = 8,
                                PromptOutcome::Back => {}
                                PromptOutcome::Abort => return ExitCode::from(130),
                            }
                        } else {
                            step = 8;
                        }
                    }
                    PromptOutcome::Back => step = 6,
                    PromptOutcome::Abort => return ExitCode::from(130),
                }
            }

            // Step 8: インストール先ディスク選択
            8 => {
                let disks = discover_disks(cli.dry_run);
                if disks.is_empty() {
                    screen.clear_and_banner(Some((8, TOTAL_QA_STEPS)), t.banner_subtitle());
                    screen.print_section_header(t.step_disk_title(), t.step_disk_desc());
                    screen.print_error(t.no_disks_found());
                    let items = vec![
                        (
                            if t.ja() {
                                "ディスクを再スキャンする"
                            } else {
                                "Rescan disks"
                            }
                            .to_string(),
                            String::new(),
                        ),
                        (
                            if t.ja() { "前の質問へ戻る" } else { "Go back" }.to_string(),
                            String::new(),
                        ),
                    ];
                    match screen.select_menu(
                        Some((8, TOTAL_QA_STEPS)),
                        t.banner_subtitle(),
                        t.step_disk_title(),
                        t.no_disks_found(),
                        &items,
                        0,
                        true,
                        t.nav_hint(),
                    ) {
                        PromptOutcome::Selected(0) => continue,
                        PromptOutcome::Selected(1) | PromptOutcome::Back => {
                            step = 7;
                            continue;
                        }
                        PromptOutcome::Abort => return ExitCode::from(130),
                        _ => continue,
                    }
                }

                let layouts: Vec<DiskLayout> = disks
                    .iter()
                    .map(|d| inspect_disk_layout(d, cli.dry_run))
                    .collect();

                let mut items: Vec<(String, String)> = layouts
                    .iter()
                    .map(|l| (l.disk.display_label(), l.brief_status(t.ja())))
                    .collect();
                items.push((
                    if t.ja() {
                        "ディスク一覧を再スキャンする"
                    } else {
                        "Rescan disks"
                    }
                    .to_string(),
                    String::new(),
                ));

                let default_idx = answers
                    .target_disk
                    .as_ref()
                    .and_then(|sel| disks.iter().position(|d| d.path == sel.path))
                    .unwrap_or(0);

                match screen.select_menu(
                    Some((8, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    t.step_disk_title(),
                    t.step_disk_desc(),
                    &items,
                    default_idx,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(idx) if idx < disks.len() => {
                        answers.target_disk = Some(disks[idx].clone());
                        let layout = &layouts[idx];
                        if !layout.has_existing_data {
                            answers.install_mode = InstallTargetMode::EraseDisk;
                            step = 9;
                        } else {
                            match choose_install_mode_for_existing_disk(
                                &screen,
                                t,
                                layout,
                                &mut answers,
                                cli.dry_run,
                            ) {
                                PromptOutcome::Selected(()) => step = 9,
                                PromptOutcome::Back => {}
                                PromptOutcome::Abort => return ExitCode::from(130),
                            }
                        }
                    }
                    PromptOutcome::Selected(_) => continue,
                    PromptOutcome::Back => step = 7,
                    PromptOutcome::Abort => return ExitCode::from(130),
                }
            }

            // Step 9: 最終確認 & インストール実行
            _ => {
                let summary_desc = format_summary(&answers, t, cli.dry_run);
                let items = vec![
                    (
                        if t.ja() {
                            "インストールを開始する"
                        } else {
                            "Start Installation"
                        }
                        .to_string(),
                        if cli.dry_run {
                            "Dry-run mode: writes JSON configs to /tmp/ringo-installer-dry-run"
                        } else if answers.is_dual_boot() {
                            if t.ja() {
                                "既存 OS・データを保持し、選択した空き領域へ Ringo OS をデュアルブート導入します"
                            } else {
                                "Preserve existing OS/data and install Ringo OS into the selected free partition for dual-boot"
                            }
                        } else if t.ja() {
                            "対象ディスクを初期化して Ringo OS をインストールします"
                        } else {
                            "Format target disk and install Ringo OS"
                        }
                        .to_string(),
                    ),
                    (
                        if t.ja() {
                            "設定を最初から見直す（言語〜ディスク）"
                        } else {
                            "Edit settings from the beginning"
                        }
                        .to_string(),
                        String::new(),
                    ),
                    (
                        if t.ja() {
                            "SPモード設定を変更する"
                        } else {
                            "Change SP Mode selection"
                        }
                        .to_string(),
                        String::new(),
                    ),
                    (
                        if t.ja() {
                            "インストール先ディスクを変更する"
                        } else {
                            "Change target disk"
                        }
                        .to_string(),
                        String::new(),
                    ),
                    (
                        if t.ja() {
                            "中止してシェルへ戻る"
                        } else {
                            "Cancel and exit to shell"
                        }
                        .to_string(),
                        String::new(),
                    ),
                ];

                match screen.select_menu(
                    None,
                    t.banner_subtitle(),
                    t.step_confirm_title(),
                    &summary_desc,
                    &items,
                    0,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(0) => {
                        if !cli.dry_run {
                            match screen.read_text(
                                None,
                                t.banner_subtitle(),
                                t.step_confirm_title(),
                                &t.confirm_warning_for(&answers),
                                "INSTALL",
                                "",
                                None,
                                true,
                                t.input_hint(),
                            ) {
                                PromptOutcome::Selected(word) if word == "INSTALL" => {}
                                PromptOutcome::Abort => return ExitCode::from(130),
                                _ => continue,
                            }
                        }

                        // Execute installation
                        screen.clear_and_banner(None, t.banner_subtitle());
                        screen.print_section_header(
                            if t.ja() {
                                "Ringo OS をインストール中..."
                            } else {
                                "Installing Ringo OS..."
                            },
                            if t.ja() {
                                "完了するまで電源を切らないでください。"
                            } else {
                                "Please do not power off your machine until installation completes."
                            },
                        );

                        let res = execute_install(
                            &answers,
                            &cli.flake_src,
                            cli.dry_run,
                            |cur, tot, msg| {
                                println!("\n  \x1b[1;36m[{cur}/{tot}]\x1b[0m {msg}");
                            },
                        );

                        match res {
                            Ok(out_dir) => {
                                show_complete(&screen, &answers, t, cli.dry_run, &out_dir);
                                return ExitCode::SUCCESS;
                            }
                            Err(e) => {
                                screen.print_error(&e);
                                screen.wait_for_enter(if t.ja() {
                                    "Enter キーで確認画面に戻ります..."
                                } else {
                                    "Press Enter to return to review screen..."
                                });
                            }
                        }
                    }
                    PromptOutcome::Selected(1) => step = 1,
                    PromptOutcome::Selected(2) => step = 7,
                    PromptOutcome::Selected(3) | PromptOutcome::Back => step = 8,
                    PromptOutcome::Selected(4) | PromptOutcome::Abort => {
                        return ExitCode::from(0);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn pick_custom_timezone(screen: &Screen, t: Text) -> PromptOutcome<String> {
    let all = list_all_timezones();
    let mut err: Option<&'static str> = None;
    let mut query = String::new();
    loop {
        match screen.read_text(
            Some((3, TOTAL_QA_STEPS)),
            t.banner_subtitle(),
            t.step_timezone_title(),
            t.step_timezone_desc(),
            t.timezone_search_prompt(),
            &query,
            err,
            true,
            t.input_hint(),
        ) {
            PromptOutcome::Selected(q) => {
                query = q.clone();
                if let Some(exact) = all.iter().find(|z| z.eq_ignore_ascii_case(&q)) {
                    return PromptOutcome::Selected(exact.clone());
                }
                let q_low = q.to_ascii_lowercase();
                let matches: Vec<String> = all
                    .iter()
                    .filter(|z| z.to_ascii_lowercase().contains(&q_low))
                    .take(15)
                    .cloned()
                    .collect();
                if matches.is_empty() {
                    err = Some(t.timezone_not_found());
                    continue;
                }
                if matches.len() == 1 {
                    return PromptOutcome::Selected(matches[0].clone());
                }
                let menu_items: Vec<(String, String)> =
                    matches.iter().map(|z| (z.clone(), String::new())).collect();
                match screen.select_menu(
                    Some((3, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    t.step_timezone_title(),
                    &format!("Matches for '{q}':"),
                    &menu_items,
                    0,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(i) => return PromptOutcome::Selected(matches[i].clone()),
                    PromptOutcome::Back => err = None,
                    PromptOutcome::Abort => return PromptOutcome::Abort,
                }
            }
            PromptOutcome::Back => return PromptOutcome::Back,
            PromptOutcome::Abort => return PromptOutcome::Abort,
        }
    }
}

fn read_confirmed_password(
    screen: &Screen,
    t: Text,
    step: (usize, usize),
    title: &str,
    desc: &str,
) -> PromptOutcome<String> {
    let mut err: Option<&'static str> = None;
    loop {
        let first = match screen.read_password(
            Some(step),
            t.banner_subtitle(),
            title,
            desc,
            t.prompt_password(),
            err,
            true,
            t.input_hint(),
        ) {
            PromptOutcome::Selected(s) => s,
            PromptOutcome::Back => return PromptOutcome::Back,
            PromptOutcome::Abort => return PromptOutcome::Abort,
        };
        if first.is_empty() {
            err = Some(t.password_empty());
            continue;
        }
        let second = match screen.read_password(
            Some(step),
            t.banner_subtitle(),
            title,
            desc,
            t.prompt_password_confirm(),
            None,
            true,
            t.input_hint(),
        ) {
            PromptOutcome::Selected(s) => s,
            PromptOutcome::Back => {
                err = None;
                continue;
            }
            PromptOutcome::Abort => return PromptOutcome::Abort,
        };
        if first != second {
            err = Some(t.password_mismatch());
            continue;
        }
        return PromptOutcome::Selected(first);
    }
}

fn resolve_sp_network(
    screen: &Screen,
    t: Text,
    answers: &mut InstallAnswers,
) -> PromptOutcome<()> {
    loop {
        let items = vec![
            (
                if t.ja() {
                    "Wi-Fi をスキャンして接続する"
                } else {
                    "Scan and connect to Wi-Fi"
                }
                .to_string(),
                String::new(),
            ),
            (
                if t.ja() {
                    "ネットワーク接続を再確認する (有線 LAN 等)"
                } else {
                    "Recheck network connection (Ethernet)"
                }
                .to_string(),
                String::new(),
            ),
            (
                if t.ja() {
                    "オフラインで標準ベースを導入し、起動後に SPモードを反映する"
                } else {
                    "Install base Ringo offline now & apply SP Mode after reboot"
                }
                .to_string(),
                if t.ja() {
                    "選択した SP 設定を /etc/nixos/sp-mode-overrides.json へ保存します"
                } else {
                    "Saves your SP preset to /etc/nixos/sp-mode-overrides.json for post-boot apply"
                }
                .to_string(),
            ),
            (
                if t.ja() {
                    "SPモードを「無し」に変更してオフラインインストール"
                } else {
                    "Switch SP Mode to 'None' for full offline install"
                }
                .to_string(),
                String::new(),
            ),
        ];

        match screen.select_menu(
            Some((7, TOTAL_QA_STEPS)),
            t.banner_subtitle(),
            t.step_network_title(),
            t.step_network_desc(),
            &items,
            0,
            true,
            t.nav_hint(),
        ) {
            PromptOutcome::Selected(0) => {
                let networks = scan_wifi_ssids();
                if networks.is_empty() {
                    screen.print_error(if t.ja() {
                        "Wi-Fi アクセスポイントが見つかりませんでした。"
                    } else {
                        "No Wi-Fi networks detected."
                    });
                    screen.wait_for_enter("Enter...");
                    continue;
                }
                match screen.select_menu(
                    Some((7, TOTAL_QA_STEPS)),
                    t.banner_subtitle(),
                    if t.ja() { "Wi-Fi ネットワーク選択" } else { "Select Wi-Fi Network" },
                    "",
                    &networks,
                    0,
                    true,
                    t.nav_hint(),
                ) {
                    PromptOutcome::Selected(i) => {
                        let ssid = &networks[i].0;
                        let pw = match screen.read_password(
                            Some((7, TOTAL_QA_STEPS)),
                            t.banner_subtitle(),
                            &format!("Wi-Fi: {ssid}"),
                            if t.ja() {
                                "パスワード不要なオープンネットワークは空のまま Enter"
                            } else {
                                "Press Enter directly for open networks"
                            },
                            t.prompt_password(),
                            None,
                            true,
                            t.input_hint(),
                        ) {
                            PromptOutcome::Selected(p) => p,
                            PromptOutcome::Back => continue,
                            PromptOutcome::Abort => return PromptOutcome::Abort,
                        };
                        match connect_wifi(ssid, &pw) {
                            Ok(()) if check_internet() => return PromptOutcome::Selected(()),
                            Ok(()) => {
                                screen.print_info(if t.ja() {
                                    "Wi-Fi 接続完了。インターネット到達を確認中..."
                                } else {
                                    "Connected to Wi-Fi. Rechecking internet..."
                                });
                                if check_internet() {
                                    return PromptOutcome::Selected(());
                                }
                            }
                            Err(e) => {
                                screen.print_error(&e);
                                screen.wait_for_enter("Enter...");
                            }
                        }
                    }
                    PromptOutcome::Back => continue,
                    PromptOutcome::Abort => return PromptOutcome::Abort,
                }
            }
            PromptOutcome::Selected(1) => {
                if check_internet() {
                    return PromptOutcome::Selected(());
                }
                screen.print_error(if t.ja() {
                    "まだインターネットに接続できていません。"
                } else {
                    "Still offline."
                });
                screen.wait_for_enter("Enter...");
            }
            PromptOutcome::Selected(2) => {
                answers.defer_sp_online_install = true;
                return PromptOutcome::Selected(());
            }
            PromptOutcome::Selected(3) => {
                answers.sp_mode = SpModeChoice::None;
                answers.defer_sp_online_install = false;
                return PromptOutcome::Selected(());
            }
            PromptOutcome::Back => return PromptOutcome::Back,
            PromptOutcome::Abort => return PromptOutcome::Abort,
            _ => {}
        }
    }
}

fn choose_install_mode_for_existing_disk(
    screen: &Screen,
    t: Text,
    layout: &DiskLayout,
    answers: &mut InstallAnswers,
    dry_run: bool,
) -> PromptOutcome<()> {
    loop {
        let (free_lbl, free_desc) = t.mode_free_partition_option();
        let (erase_lbl, erase_desc) = t.mode_erase_disk_option(&layout.disk.path);
        let items = vec![
            (free_lbl.to_string(), free_desc.to_string()),
            (erase_lbl, erase_desc),
        ];
        let default_idx = match answers.install_mode {
            InstallTargetMode::FreePartition { .. } => 0,
            InstallTargetMode::EraseDisk => 0,
        };
        match screen.select_menu(
            Some((8, TOTAL_QA_STEPS)),
            t.banner_subtitle(),
            t.step_disk_mode_title(),
            &t.step_disk_mode_desc(layout),
            &items,
            default_idx,
            true,
            t.nav_hint(),
        ) {
            PromptOutcome::Selected(0) => {
                match choose_free_partition_target(screen, t, layout, answers, dry_run) {
                    PromptOutcome::Selected(()) => return PromptOutcome::Selected(()),
                    PromptOutcome::Back => continue,
                    PromptOutcome::Abort => return PromptOutcome::Abort,
                }
            }
            PromptOutcome::Selected(1) => {
                answers.install_mode = InstallTargetMode::EraseDisk;
                return PromptOutcome::Selected(());
            }
            PromptOutcome::Back => return PromptOutcome::Back,
            PromptOutcome::Abort => return PromptOutcome::Abort,
            _ => {}
        }
    }
}

fn choose_free_partition_target(
    screen: &Screen,
    t: Text,
    layout: &DiskLayout,
    answers: &mut InstallAnswers,
    dry_run: bool,
) -> PromptOutcome<()> {
    let esps = if answers.boot_mode == BootMode::Uefi {
        discover_all_esps(&layout.disk.path, dry_run)
    } else {
        Vec::new()
    };
    let has_esp = !esps.is_empty();
    let candidates = eligible_free_targets(layout, answers.boot_mode, has_esp);

    if candidates.is_empty() {
        let items = vec![
            (
                if t.ja() {
                    "インストール方式の選択へ戻る（ディスク消去など）"
                } else {
                    "Return to install mode selection (e.g. Erase disk)"
                }
                .to_string(),
                String::new(),
            ),
        ];
        return match screen.select_menu(
            Some((8, TOTAL_QA_STEPS)),
            t.banner_subtitle(),
            t.step_partition_title(),
            &t.no_free_targets_desc(answers.boot_mode, has_esp, layout),
            &items,
            0,
            true,
            t.nav_hint(),
        ) {
            PromptOutcome::Abort => PromptOutcome::Abort,
            _ => PromptOutcome::Back,
        };
    }

    let create_new_esp_if_gap = answers.boot_mode == BootMode::Uefi && !has_esp;
    let create_bios_grub_if_gap = answers.boot_mode == BootMode::Bios
        && layout.table == PartitionTable::Gpt
        && !layout.partitions.iter().any(|p| p.is_bios_grub);

    let esp_note = if answers.boot_mode == BootMode::Uefi {
        if let Some(first_esp) = esps.first() {
            if t.ja() {
                format!(
                    "\n検出された EFI パーティション: {} ({}) を /boot/efi として共有します（フォーマットしません）。",
                    first_esp.path,
                    first_esp.size_human()
                )
            } else {
                format!(
                    "\nDetected EFI System Partition: {} ({}) will be shared at /boot/efi (never formatted).",
                    first_esp.path,
                    first_esp.size_human()
                )
            }
        } else if t.ja() {
            "\n既存の EFI パーティションがないため、未割り当て領域の先頭に 512 MiB の EFI パーティションを自動作成します。"
                .to_string()
        } else {
            "\nNo existing EFI partition found; a 512 MiB ESP will be created in the chosen unallocated space."
                .to_string()
        }
    } else {
        String::new()
    };

    let items: Vec<(String, String)> = candidates
        .iter()
        .map(|cand| match cand {
            PartitionTarget::UnallocatedSpace(r) => {
                let title = if t.ja() {
                    format!(
                        "未割り当て領域  {:>8}  [空き領域 — 推奨]",
                        r.size_human()
                    )
                } else {
                    format!(
                        "Unallocated Space  {:>8}  [Free space — Recommended]",
                        r.size_human()
                    )
                };
                let mut desc = if t.ja() {
                    "既存パーティションに触れず、空き領域に Ringo 用 ext4 パーティションを作成"
                        .to_string()
                } else {
                    "Creates a new ext4 root partition in free space without touching existing partitions"
                        .to_string()
                };
                if create_new_esp_if_gap {
                    desc.push_str(if t.ja() {
                        "（先頭に 512 MiB EFI を作成）"
                    } else {
                        " (+ 512 MiB EFI partition)"
                    });
                } else if create_bios_grub_if_gap {
                    desc.push_str(if t.ja() {
                        "（先頭に 1 MiB BIOS Boot を作成）"
                    } else {
                        " (+ 1 MiB BIOS Boot partition)"
                    });
                }
                (title, desc)
            }
            PartitionTarget::ExistingPartition(p) => {
                if p.is_empty_unformatted() {
                    let title = if t.ja() {
                        format!(
                            "{}  {:>8}  [空き / 未フォーマット — 推奨]",
                            p.path,
                            p.size_human()
                        )
                    } else {
                        format!(
                            "{}  {:>8}  [Empty / Unformatted — Recommended]",
                            p.path,
                            p.size_human()
                        )
                    };
                    let desc = if t.ja() {
                        "このパーティションのみ ext4 で初期化（他のパーティション・既存 OS は保持）"
                    } else {
                        "Formats ONLY this partition as ext4 (all other partitions and OSes preserved)"
                    };
                    (title, desc.to_string())
                } else if p.is_ringo_root() {
                    let title = if t.ja() {
                        format!(
                            "{}  {:>8}  [既存の Ringo OS ({})]",
                            p.path,
                            p.size_human(),
                            p.fstype
                        )
                    } else {
                        format!(
                            "{}  {:>8}  [Existing Ringo OS ({})]",
                            p.path,
                            p.size_human(),
                            p.fstype
                        )
                    };
                    let desc = if t.ja() {
                        "既存の Ringo パーティションのみ初期化して再インストール（他の OS は保持）"
                    } else {
                        "Reinstalls Ringo in-place by formatting ONLY this partition (other OSes preserved)"
                    };
                    (title, desc.to_string())
                } else {
                    let lbl = if !p.label.is_empty() {
                        format!(" \"{}\"", p.label)
                    } else {
                        String::new()
                    };
                    let title = format!(
                        "{}  {:>8}  [{}{}]",
                        p.path,
                        p.size_human(),
                        p.fstype,
                        lbl
                    );
                    let desc = if t.ja() {
                        "⚠ このパーティション内のデータのみ消去し ext4 で初期化（他のパーティションは保持）"
                    } else {
                        "⚠ Formats ONLY this partition as ext4 (other partitions and OSes preserved)"
                    };
                    (title, desc.to_string())
                }
            }
        })
        .collect();

    loop {
        match screen.select_menu(
            Some((8, TOTAL_QA_STEPS)),
            t.banner_subtitle(),
            t.step_partition_title(),
            &t.step_partition_desc(&layout.disk.path, &esp_note),
            &items,
            0,
            true,
            t.nav_hint(),
        ) {
            PromptOutcome::Selected(idx) => {
                let chosen = candidates[idx].clone();
                let is_gap = matches!(chosen, PartitionTarget::UnallocatedSpace(_));
                let shared_esp = if answers.boot_mode == BootMode::Uefi && !esps.is_empty() {
                    if esps.len() == 1 {
                        Some(esps[0].clone())
                    } else {
                        let esp_items: Vec<(String, String)> = esps
                            .iter()
                            .map(|e| {
                                let lbl = if !e.label.is_empty() {
                                    format!(" \"{}\"", e.label)
                                } else {
                                    String::new()
                                };
                                let same = if e.disk_path == layout.disk.path {
                                    if t.ja() { " [選択ディスク上 — 推奨]" } else { " [same disk — Recommended]" }
                                } else {
                                    ""
                                };
                                (
                                    format!("{}  {:>8}  {}{}{}", e.path, e.size_human(), e.fstype, lbl, same),
                                    if t.ja() {
                                        "既存ファイルを保持したまま /boot/efi として共有"
                                    } else {
                                        "Mounted at /boot/efi without formatting"
                                    }
                                    .to_string(),
                                )
                            })
                            .collect();
                        match screen.select_menu(
                            Some((8, TOTAL_QA_STEPS)),
                            t.banner_subtitle(),
                            t.step_esp_title(),
                            t.step_esp_desc(),
                            &esp_items,
                            0,
                            true,
                            t.nav_hint(),
                        ) {
                            PromptOutcome::Selected(ei) => Some(esps[ei].clone()),
                            PromptOutcome::Back => continue,
                            PromptOutcome::Abort => return PromptOutcome::Abort,
                        }
                    }
                } else {
                    None
                };

                answers.install_mode = InstallTargetMode::FreePartition {
                    target: chosen,
                    shared_esp,
                    create_new_esp: is_gap && create_new_esp_if_gap,
                    create_bios_grub: is_gap && create_bios_grub_if_gap,
                };
                return PromptOutcome::Selected(());
            }
            PromptOutcome::Back => return PromptOutcome::Back,
            PromptOutcome::Abort => return PromptOutcome::Abort,
        }
    }
}

fn format_summary(a: &InstallAnswers, t: Text, dry_run: bool) -> String {
    let region = a.region();
    let region_name = if t.ja() { region.name_ja } else { region.name_en };
    let admin_line = if a.user_is_admin {
        if t.ja() {
            format!("{} (ユーザー＝管理者)", a.user_name)
        } else {
            format!("{} (same as user)", a.user_name)
        }
    } else {
        format!("{} ({})", a.effective_admin_name(), if t.ja() { "別アカウント" } else { "separate" })
    };
    let disk_line = a
        .target_disk
        .as_ref()
        .map(|d| d.display_label())
        .unwrap_or_else(|| "-".to_string());
    let (mode_line, boot_line) = match &a.install_mode {
        InstallTargetMode::EraseDisk => {
            let m = if t.ja() {
                "ディスク全消去（単独インストール）".to_string()
            } else {
                "Erase entire disk (Single OS)".to_string()
            };
            let b = match a.boot_mode {
                BootMode::Uefi => "UEFI (systemd-boot, /boot)".to_string(),
                BootMode::Bios => "Legacy BIOS (GRUB2)".to_string(),
            };
            (m, b)
        }
        InstallTargetMode::FreePartition {
            target,
            shared_esp,
            create_new_esp,
            ..
        } => {
            let tgt = target.summary_label(t.ja());
            let m = if t.ja() {
                format!("空きパーティション導入（デュアルブート）→ {tgt}")
            } else {
                format!("Free partition install (Dual-Boot) -> {tgt}")
            };
            let b = match a.boot_mode {
                BootMode::Uefi => {
                    if let Some(esp) = shared_esp {
                        if t.ja() {
                            format!("UEFI GRUB2 + os-prober（共有 ESP: {} → /boot/efi・非フォーマット）", esp.path)
                        } else {
                            format!("UEFI GRUB2 + os-prober (shared ESP: {} -> /boot/efi, preserved)", esp.path)
                        }
                    } else if *create_new_esp {
                        if t.ja() {
                            "UEFI GRUB2 + os-prober（空き領域に 512 MiB ESP を新規作成 → /boot/efi）".to_string()
                        } else {
                            "UEFI GRUB2 + os-prober (new 512 MiB ESP in free space -> /boot/efi)".to_string()
                        }
                    } else {
                        "UEFI GRUB2 + os-prober (/boot/efi)".to_string()
                    }
                }
                BootMode::Bios => {
                    if t.ja() {
                        "Legacy BIOS GRUB2 + os-prober（デュアルブート）".to_string()
                    } else {
                        "Legacy BIOS GRUB2 + os-prober (Dual-Boot)".to_string()
                    }
                }
            };
            (m, b)
        }
    };
    let sp_suffix = if a.defer_sp_online_install {
        if t.ja() {
            " [オフライン先行導入・起動後反映]"
        } else {
            " [deferred online apply after reboot]"
        }
    } else {
        ""
    };

    if t.ja() {
        format!(
            "  言語           : {} ({})\n  キーボード配列 : {}\n  タイムゾーン   : {}\n  地域           : {} ({})\n  ユーザー名     : {}\n  管理者         : {}\n  パスワード     : 設定済み\n  SPモード       : {}{}\n  初期アプリ     : {}\n  対象ディスク   : {}\n  導入方式       : {}\n  ブート構成     : {}{}",
            match a.language { Language::Japanese => "日本語", Language::English => "English" },
            a.language.locale(),
            t.kb_label(a.keyboard),
            a.timezone,
            region_name,
            region.locale,
            a.user_name,
            admin_line,
            t.sp_short_name(a.sp_mode),
            sp_suffix,
            t.initial_apps_summary(a.sp_mode),
            disk_line,
            mode_line,
            boot_line,
            if dry_run { "\n  モード         : DRY-RUN (ディスク書き込みなし)" } else { "" },
        )
    } else {
        format!(
            "  Language       : {} ({})\n  Keyboard       : {}\n  Timezone       : {}\n  Region         : {} ({})\n  Username       : {}\n  Administrator  : {}\n  Passwords      : Configured\n  SP Mode        : {}{}\n  Initial Apps   : {}\n  Target Disk    : {}\n  Install Mode   : {}\n  Bootloader     : {}{}",
            match a.language { Language::Japanese => "Japanese", Language::English => "English" },
            a.language.locale(),
            t.kb_label(a.keyboard),
            a.timezone,
            region_name,
            region.locale,
            a.user_name,
            admin_line,
            t.sp_short_name(a.sp_mode),
            sp_suffix,
            t.initial_apps_summary(a.sp_mode),
            disk_line,
            mode_line,
            boot_line,
            if dry_run { "\n  Mode           : DRY-RUN (no disk changes)" } else { "" },
        )
    }
}

fn show_complete(
    screen: &Screen,
    answers: &InstallAnswers,
    t: Text,
    dry_run: bool,
    out_dir: &PathBuf,
) {
    screen.clear_and_banner(None, t.banner_subtitle());
    let title = if t.ja() {
        "✓ Ringo OS のインストールが完了しました！"
    } else {
        "✓ Ringo OS Installation Complete!"
    };
    let mut desc = if dry_run {
        format!(
            "Dry-run JSON files written to:\n  {}/ringo-install.json\n  {}/sp-mode-overrides.json",
            out_dir.display(),
            out_dir.display()
        )
    } else if t.ja() {
        "USB メディアを取り外してから再起動してください。\n初回起動後、ネットワークに接続すると選択した SPモードに応じた Flatpak アプリが自動で導入されます。\n起動後の更新や SPモード切替は「システム設定 → ソフトウェアアップデート / SPモード」から行えます。".to_string()
    } else {
        "Remove the USB installation media before rebooting.\nOn first boot with internet access, Flatpak apps matching your SP Mode selection will install automatically.\nYou can update the system or switch SP Mode anytime from System Settings -> Software Update / SP Mode.".to_string()
    };
    if !dry_run && answers.is_dual_boot() {
        desc.push_str(if t.ja() {
            "\n\n※ デュアルブート構成: 起動時の GRUB メニュー（5 秒表示）から Ringo OS または既存の OS（Windows / 他の Linux 等）を選択できます。"
        } else {
            "\n\nNote (Dual-Boot): Use the GRUB boot menu (5-second timeout) at startup to choose between Ringo OS and your existing OS (Windows / other Linux)."
        });
    }
    if answers.defer_sp_online_install {
        desc.push_str(if t.ja() {
            "\n\n※ オフライン導入のため、起動後にネットワークへ接続してから次を実行すると SPモードの全パッケージが反映されます:\n  sudo nixos-rebuild switch --flake /etc/nixos#ringo-sp --no-update-lock-file"
        } else {
            "\n\nNote: After connecting to the internet on first boot, run to apply full SP Mode packages:\n  sudo nixos-rebuild switch --flake /etc/nixos#ringo-sp --no-update-lock-file"
        });
    }
    screen.print_section_header(title, &desc);

    if dry_run {
        screen.wait_for_enter(if t.ja() {
            "Enter キーで終了します..."
        } else {
            "Press Enter to exit..."
        });
        return;
    }

    let items = vec![
        (
            if t.ja() { "今すぐ再起動する" } else { "Reboot now" }.to_string(),
            String::new(),
        ),
        (
            if t.ja() { "電源を切る" } else { "Power off" }.to_string(),
            String::new(),
        ),
        (
            if t.ja() { "シェルへ抜ける" } else { "Drop to shell" }.to_string(),
            String::new(),
        ),
    ];
    match screen.select_menu(
        None,
        t.banner_subtitle(),
        title,
        &desc,
        &items,
        0,
        false,
        t.nav_hint(),
    ) {
        PromptOutcome::Selected(0) => {
            let _ = Command::new("systemctl").arg("reboot").status();
        }
        PromptOutcome::Selected(1) => {
            let _ = Command::new("systemctl").arg("poweroff").status();
        }
        _ => {}
    }
}
