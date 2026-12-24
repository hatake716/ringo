//! System page: About This Computer (`hostnamed`, `/proc`, `statvfs`),
//! Date & Time (`timedated`, `clock-format`), and Region & Language (`localed`).

use std::cell::Cell;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;

use adw::prelude::*;

use crate::helpers;

const HOSTNAME: &str = "org.freedesktop.hostname1";
const HOSTNAME_PATH: &str = "/org/freedesktop/hostname1";
const TIMEDATE: &str = "org.freedesktop.timedate1";
const TIMEDATE_PATH: &str = "/org/freedesktop/timedate1";
const LOCALE: &str = "org.freedesktop.locale1";
const LOCALE_PATH: &str = "/org/freedesktop/locale1";
const ACCOUNTS: &str = "org.freedesktop.Accounts";
const ACCOUNTS_USER_IFACE: &str = "org.freedesktop.Accounts.User";
const FCITX: &str = "org.fcitx.Fcitx5";
const FCITX_PATH: &str = "/controller";
const FCITX_IFACE: &str = "org.fcitx.Fcitx.Controller1";
const INPUT_SOURCES_SCHEMA: &str = "org.gnome.desktop.input-sources";

struct LanguageChoice {
    locale: &'static str,
    language_env: &'static str,
    label: &'static str,
}

const LANGUAGE_CHOICES: &[LanguageChoice] = &[
    LanguageChoice {
        locale: "ja_JP.UTF-8",
        language_env: "ja_JP:ja",
        label: "日本語",
    },
    LanguageChoice {
        locale: "en_US.UTF-8",
        language_env: "en_US:en",
        label: "英語 (English)",
    },
];

struct KeyboardChoice {
    code: &'static str,
    label: &'static str,
}

const KEYBOARD_CHOICES: &[KeyboardChoice] = &[
    KeyboardChoice {
        code: "jp",
        label: "日本語 (JIS)",
    },
    KeyboardChoice {
        code: "us",
        label: "英語 (US)",
    },
];

const LOCALE_CATEGORIES: &[&str] = &[
    "LC_ADDRESS",
    "LC_IDENTIFICATION",
    "LC_MEASUREMENT",
    "LC_MONETARY",
    "LC_NAME",
    "LC_NUMERIC",
    "LC_PAPER",
    "LC_TELEPHONE",
    "LC_TIME",
];

fn system_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok()
}

fn get_prop(service: &str, path: &str, name: &str) -> Option<glib::Variant> {
    let bus = system_bus()?;
    let res = bus
        .call_sync(
            Some(service),
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&(service, name).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    res.get::<(glib::Variant,)>().map(|(v,)| v)
}

fn call_method(service: &str, path: &str, method: &str, args: &glib::Variant) -> Option<String> {
    let Some(bus) = system_bus() else {
        return Some("システムバスに接続できない".to_string());
    };
    if let Err(err) = bus.call_sync(
        Some(service),
        path,
        service,
        method,
        Some(args),
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        gio::Cancellable::NONE,
    ) {
        let msg = err.message();
        if msg.contains("AuthorizationRequired") || msg.to_lowercase().contains("not authorized") {
            Some("変更するには管理者の許可が要る".to_string())
        } else {
            Some(helpers::dbus_short_error(&err))
        }
    } else {
        None
    }
}

fn cpu_name() -> String {
    if let Ok(content) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in content.lines() {
            if line.starts_with("model name") {
                if let Some((_, val)) = line.split_once(':') {
                    return val.trim().to_string();
                }
            }
        }
    }
    "不明".to_string()
}

fn memory_gib() -> String {
    if let Ok(content) = std::fs::read_to_string("/proc/meminfo") {
        for line in content.lines() {
            if line.starts_with("MemTotal") {
                if let Some(kib) = line
                    .split_whitespace()
                    .find_map(|tok| tok.parse::<f64>().ok())
                {
                    return format!("{:.1} GiB", kib / 1024.0 / 1024.0);
                }
            }
        }
    }
    "不明".to_string()
}

fn disk_size() -> String {
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(b"/\0".as_ptr() as *const libc::c_char, &mut st) };
    if rc == 0 {
        let total = (st.f_blocks as f64) * (st.f_frsize as f64);
        if total >= 1_000_000_000_000.0 {
            format!("{:.1} TB", total / 1_000_000_000_000.0)
        } else {
            format!("{:.1} GB", total / 1_000_000_000.0)
        }
    } else {
        "不明".to_string()
    }
}

fn list_timezones() -> Vec<String> {
    let Some(bus) = system_bus() else {
        return Vec::new();
    };
    let Ok(res) = bus.call_sync(
        Some(TIMEDATE),
        TIMEDATE_PATH,
        TIMEDATE,
        "ListTimezones",
        None,
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    ) else {
        return Vec::new();
    };
    res.get::<(Vec<String>,)>().map(|(v,)| v).unwrap_or_default()
}

fn about_group(root: &gtk::Box) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("このシステムについて")
        .build();

    let name_row = adw::EntryRow::builder().title("デバイス名").build();
    let current = get_prop(HOSTNAME, HOSTNAME_PATH, "Hostname")
        .and_then(|v| v.get::<String>())
        .unwrap_or_default();
    name_row.set_text(&current);
    let root_err = root.clone();
    let current_cmp = current.clone();
    name_row.connect_apply(move |row| {
        let value = row.text().trim().to_string();
        if value.is_empty() || value == current_cmp {
            return;
        }
        if let Some(err) = call_method(
            HOSTNAME,
            HOSTNAME_PATH,
            "SetHostname",
            &(value, false).to_variant(),
        ) {
            helpers::show_error_for(&root_err, "デバイス名を変えられなかった", &err);
            row.set_text(&current_cmp);
        }
    });
    group.add(&name_row);

    let prop_str = |k: &str| {
        get_prop(HOSTNAME, HOSTNAME_PATH, k)
            .and_then(|v| v.get::<String>())
            .filter(|s| !s.is_empty())
    };
    let vendor = prop_str("HardwareVendor").unwrap_or_default();
    let model = prop_str("HardwareModel").unwrap_or_default();
    let machine = format!("{vendor} {model}").trim().to_string();

    let rows = [
        ("機種", if machine.is_empty() { "不明".to_string() } else { machine }),
        ("OS", prop_str("OperatingSystemPrettyName").unwrap_or_else(|| "不明".to_string())),
        ("プロファイル", crate::sp_mode::active_profile_label().to_string()),
        ("プロセッサ", cpu_name()),
        ("メモリ", memory_gib()),
        ("起動ディスク", disk_size()),
        ("ファームウェア", prop_str("FirmwareVersion").unwrap_or_else(|| "不明".to_string())),
    ];
    for (title, val) in rows {
        let row = adw::ActionRow::builder().title(title).build();
        row.add_suffix(&helpers::dim_value_label(&val, true, false, None));
        group.add(&row);
    }
    group
}

fn datetime_group(root: &gtk::Box) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("日付と時刻").build();

    let ntp_row = adw::SwitchRow::builder()
        .title("日付と時刻を自動設定")
        .subtitle("ネットワーク上の時刻サーバーに合わせる")
        .build();
    let ntp_active = get_prop(TIMEDATE, TIMEDATE_PATH, "NTP")
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false);
    ntp_row.set_active(ntp_active);
    let root_ntp = root.clone();
    ntp_row.connect_active_notify(move |row| {
        if let Some(err) = call_method(
            TIMEDATE,
            TIMEDATE_PATH,
            "SetNTP",
            &(row.is_active(), false).to_variant(),
        ) {
            helpers::show_error_for(&root_ntp, "自動設定を切り替えられなかった", &err);
        }
    });
    group.add(&ntp_row);

    let zones = list_timezones();
    let tz_row = adw::ComboRow::builder().title("タイムゾーン").build();
    if !zones.is_empty() {
        let zone_refs: Vec<&str> = zones.iter().map(|s| s.as_str()).collect();
        tz_row.set_model(Some(&gtk::StringList::new(&zone_refs)));
        let current = get_prop(TIMEDATE, TIMEDATE_PATH, "Timezone")
            .and_then(|v| v.get::<String>())
            .unwrap_or_default();
        if let Some(pos) = zones.iter().position(|z| z == &current) {
            tz_row.set_selected(pos as u32);
        }
        tz_row.set_enable_search(true);
        let root_tz = root.clone();
        let zones_cb = zones;
        tz_row.connect_selected_notify(move |row| {
            let Some(val) = zones_cb.get(row.selected() as usize) else {
                return;
            };
            let cur = get_prop(TIMEDATE, TIMEDATE_PATH, "Timezone")
                .and_then(|v| v.get::<String>())
                .unwrap_or_default();
            if val == &cur {
                return;
            }
            if let Some(err) = call_method(
                TIMEDATE,
                TIMEDATE_PATH,
                "SetTimezone",
                &(val.as_str(), false).to_variant(),
            ) {
                helpers::show_error_for(&root_tz, "タイムゾーンを変えられなかった", &err);
            }
        });
    } else {
        tz_row.set_subtitle("一覧を取得できない");
    }
    group.add(&tz_row);

    if let Some(iface) = helpers::try_settings("org.gnome.desktop.interface") {
        let fmt_row = adw::ComboRow::builder().title("時刻の表記").build();
        fmt_row.set_model(Some(&gtk::StringList::new(&["24 時間制", "12 時間制"])));
        let cur = iface.string("clock-format");
        fmt_row.set_selected(if cur == "12h" { 1 } else { 0 });
        fmt_row.connect_selected_notify(move |row| {
            let val = if row.selected() == 1 { "12h" } else { "24h" };
            let _ = iface.set_string("clock-format", val);
        });
        group.add(&fmt_row);
    }

    group
}

fn locale_env_path() -> PathBuf {
    glib::user_config_dir()
        .join("environment.d")
        .join("90-ringo-locale.conf")
}

fn parse_locale_from_env_text(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            if key.trim() == "LANG" {
                let cleaned = val.trim().trim_matches(|c| c == '"' || c == '\'');
                if !cleaned.is_empty() {
                    return Some(cleaned.to_string());
                }
            }
        }
    }
    None
}

fn render_locale_env_file(locale: &str, language_env: &str) -> String {
    let mut out = String::from("# Managed by Ringo System Settings\n");
    out.push_str(&format!("LANG={locale}\n"));
    out.push_str(&format!("LANGUAGE={language_env}\n"));
    for cat in LOCALE_CATEGORIES {
        out.push_str(&format!("{cat}={locale}\n"));
    }
    out
}

fn locale_choice_index(locale: &str) -> u32 {
    if locale.trim().to_ascii_lowercase().starts_with("en") {
        1
    } else {
        0
    }
}

fn keyboard_choice_index_from_sources(sources: &[(String, String)]) -> Option<u32> {
    for (src_type, code) in sources {
        if src_type != "xkb" {
            continue;
        }
        let base = code.split('+').next().unwrap_or("");
        return match base {
            "us" => Some(1),
            "jp" => Some(0),
            _ => None,
        };
    }
    None
}

fn keyboard_choice_index_from_layout(layout: &str) -> u32 {
    let first = layout.split(',').next().unwrap_or("");
    let base = first.split('+').next().unwrap_or("");
    if base == "us" { 1 } else { 0 }
}

fn rewrite_fcitx5_group_items(items: &[(String, String)], layout: &str) -> Vec<(String, String)> {
    let target_kb = format!("keyboard-{layout}");
    let mut out = Vec::with_capacity(items.len() + 1);
    let mut saw_keyboard = false;
    for (name, item_layout) in items {
        if name.starts_with("keyboard-") {
            if !saw_keyboard {
                out.push((target_kb.clone(), String::new()));
                saw_keyboard = true;
            }
        } else if item_layout.is_empty() {
            out.push((name.clone(), String::new()));
        } else {
            out.push((name.clone(), layout.to_string()));
        }
    }
    if !saw_keyboard {
        out.insert(0, (target_kb, String::new()));
    }
    out
}

fn accounts_user_path() -> String {
    let uid = unsafe { libc::getuid() };
    format!("/org/freedesktop/Accounts/User{uid}")
}

fn detect_current_locale_index() -> u32 {
    if let Ok(content) = std::fs::read_to_string(locale_env_path()) {
        if let Some(lang) = parse_locale_from_env_text(&content) {
            return locale_choice_index(&lang);
        }
    }
    if let Some(lang) = get_prop(ACCOUNTS, &accounts_user_path(), "Language")
        .and_then(|v| v.get::<String>())
        .filter(|s| !s.is_empty())
    {
        return locale_choice_index(&lang);
    }
    if let Some(lang) = get_prop(LOCALE, LOCALE_PATH, "Locale")
        .and_then(|v| v.get::<Vec<String>>())
        .and_then(|v| v.into_iter().find_map(|s| s.strip_prefix("LANG=").map(str::to_string)))
        .filter(|s| !s.is_empty())
    {
        return locale_choice_index(&lang);
    }
    if let Ok(lang) = std::env::var("LANG") {
        if !lang.is_empty() {
            return locale_choice_index(&lang);
        }
    }
    0
}

fn apply_locale(choice: &LanguageChoice) -> Result<(), String> {
    let path = locale_env_path();
    let Some(parent) = path.parent() else {
        return Err("設定ファイルの保存先を解決できない".to_string());
    };
    std::fs::create_dir_all(parent)
        .map_err(|err| format!("設定ディレクトリを作成できなかった: {err}"))?;
    let tmp_path = parent.join("90-ringo-locale.conf.tmp");
    let content = render_locale_env_file(choice.locale, choice.language_env);
    std::fs::write(&tmp_path, content)
        .map_err(|err| format!("一時設定ファイルを書き込めなかった: {err}"))?;
    std::fs::rename(&tmp_path, &path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("設定ファイルを保存できなかった: {err}")
    })?;

    // Best-effort AccountsService sync.
    if let Some(bus) = system_bus() {
        let user_path = accounts_user_path();
        if let Err(err) = bus.call_sync(
            Some(ACCOUNTS),
            &user_path,
            ACCOUNTS_USER_IFACE,
            "SetLanguage",
            Some(&(choice.locale,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            3000,
            gio::Cancellable::NONE,
        ) {
            eprintln!("AccountsService SetLanguage skipped: {}", err.message());
        }
    }

    // Best-effort propagation to systemd --user and D-Bus activation environment.
    let mut env_args = vec![
        format!("LANG={}", choice.locale),
        format!("LANGUAGE={}", choice.language_env),
    ];
    for cat in LOCALE_CATEGORIES {
        env_args.push(format!("{cat}={}", choice.locale));
    }
    let _ = Command::new("systemctl")
        .args(["--user", "set-environment"])
        .args(&env_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("dbus-update-activation-environment")
        .arg("--systemd")
        .args(&env_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    Ok(())
}

fn sync_fcitx5_layout(layout: &str) {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let Ok(group_res) = bus.call_sync(
        Some(FCITX),
        FCITX_PATH,
        FCITX_IFACE,
        "CurrentInputMethodGroup",
        None,
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    ) else {
        return;
    };
    let Some((group_name,)) = group_res.get::<(String,)>() else {
        return;
    };
    let Ok(info_res) = bus.call_sync(
        Some(FCITX),
        FCITX_PATH,
        FCITX_IFACE,
        "InputMethodGroupInfo",
        Some(&(group_name.as_str(),).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    ) else {
        return;
    };
    let Some((_default_layout, items)) = info_res.get::<(String, Vec<(String, String)>)>() else {
        return;
    };
    let new_items = rewrite_fcitx5_group_items(&items, layout);
    let _ = bus.call_sync(
        Some(FCITX),
        FCITX_PATH,
        FCITX_IFACE,
        "SetInputMethodGroupInfo",
        Some(&(group_name.as_str(), layout, new_items).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    );
    let _ = bus.call_sync(
        Some(FCITX),
        FCITX_PATH,
        FCITX_IFACE,
        "Save",
        None,
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    );
}

fn read_input_sources(settings: &gio::Settings) -> Vec<(String, String)> {
    settings
        .value("sources")
        .get::<Vec<(String, String)>>()
        .unwrap_or_default()
}

fn apply_keyboard_layout(input_sources: Option<&gio::Settings>, layout: &str) -> Result<(), String> {
    let Some(settings) = input_sources else {
        return Err("入力ソースのスキーマが見つからない".to_string());
    };
    let val = vec![("xkb".to_string(), layout.to_string())].to_variant();
    settings
        .set_value("sources", &val)
        .map_err(|err| format!("キーボード配列を保存できなかった: {}", err.message))?;
    sync_fcitx5_layout(layout);
    Ok(())
}

pub(crate) fn build_keyboard_layout_row(root: &gtk::Box) -> adw::ComboRow {
    let input_sources = helpers::try_settings(INPUT_SOURCES_SCHEMA);
    let kb_labels: Vec<&str> = KEYBOARD_CHOICES.iter().map(|c| c.label).collect();
    let kb_row = adw::ComboRow::builder().title("キーボード配列").build();
    kb_row.set_model(Some(&gtk::StringList::new(&kb_labels)));
    let initial_kb_idx = input_sources
        .as_ref()
        .and_then(|s| keyboard_choice_index_from_sources(&read_input_sources(s)))
        .unwrap_or_else(|| {
            let layout = get_prop(LOCALE, LOCALE_PATH, "X11Layout")
                .and_then(|v| v.get::<String>())
                .unwrap_or_default();
            keyboard_choice_index_from_layout(&layout)
        });
    kb_row.set_selected(initial_kb_idx);

    let kb_syncing = Rc::new(Cell::new(false));
    let kb_applied = Rc::new(Cell::new(initial_kb_idx));
    if let Some(settings) = input_sources.clone() {
        let root_kb = root.clone();
        let kb_syncing_cb = Rc::clone(&kb_syncing);
        let kb_applied_cb = Rc::clone(&kb_applied);
        let settings_cb = settings.clone();
        kb_row.connect_selected_notify(move |row| {
            if kb_syncing_cb.get() {
                return;
            }
            let idx = row.selected();
            if idx == kb_applied_cb.get() {
                return;
            }
            let Some(choice) = KEYBOARD_CHOICES.get(idx as usize) else {
                return;
            };
            match apply_keyboard_layout(Some(&settings_cb), choice.code) {
                Ok(()) => {
                    kb_applied_cb.set(idx);
                }
                Err(err) => {
                    kb_syncing_cb.set(true);
                    row.set_selected(kb_applied_cb.get());
                    kb_syncing_cb.set(false);
                    helpers::show_error_for(&root_kb, "キーボード配列を変えられなかった", &err);
                }
            }
        });

        let kb_row_weak = kb_row.downgrade();
        let kb_syncing_ext = Rc::clone(&kb_syncing);
        let kb_applied_ext = Rc::clone(&kb_applied);
        settings.connect_changed(Some("sources"), move |s, _| {
            let Some(row) = kb_row_weak.upgrade() else {
                return;
            };
            if let Some(idx) = keyboard_choice_index_from_sources(&read_input_sources(s)) {
                kb_applied_ext.set(idx);
                if row.selected() != idx {
                    kb_syncing_ext.set(true);
                    row.set_selected(idx);
                    kb_syncing_ext.set(false);
                }
            }
        });
    } else {
        kb_row.set_sensitive(false);
        kb_row.set_subtitle("入力ソースの設定スキーマを読み込めない");
    }
    kb_row
}

fn region_group(root: &gtk::Box) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("地域と言語")
        .description("言語は新しく起動するアプリから反映され、デスクトップ全体への反映には再ログインが必要です。キーボード配列は即座に反映されます。")
        .build();

    let lang_labels: Vec<&str> = LANGUAGE_CHOICES.iter().map(|c| c.label).collect();
    let lang_row = adw::ComboRow::builder().title("言語").build();
    lang_row.set_model(Some(&gtk::StringList::new(&lang_labels)));
    let initial_lang_idx = detect_current_locale_index();
    lang_row.set_selected(initial_lang_idx);
    let lang_syncing = Rc::new(Cell::new(false));
    let lang_applied = Rc::new(Cell::new(initial_lang_idx));
    let root_lang = root.clone();
    let lang_syncing_cb = Rc::clone(&lang_syncing);
    let lang_applied_cb = Rc::clone(&lang_applied);
    lang_row.connect_selected_notify(move |row| {
        if lang_syncing_cb.get() {
            return;
        }
        let idx = row.selected();
        if idx == lang_applied_cb.get() {
            return;
        }
        let Some(choice) = LANGUAGE_CHOICES.get(idx as usize) else {
            return;
        };
        match apply_locale(choice) {
            Ok(()) => {
                lang_applied_cb.set(idx);
                row.set_subtitle("変更を保存しました（全体への反映は再ログイン後）");
            }
            Err(err) => {
                lang_syncing_cb.set(true);
                row.set_selected(lang_applied_cb.get());
                lang_syncing_cb.set(false);
                helpers::show_error_for(&root_lang, "言語を変えられなかった", &err);
            }
        }
    });
    group.add(&lang_row);

    group.add(&build_keyboard_layout_row(root));

    group
}

pub fn build_system_page() -> gtk::Box {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_vexpand(true);
    root.set_hexpand(true);

    let nav_view = adw::NavigationView::new();
    nav_view.set_vexpand(true);
    nav_view.set_hexpand(true);

    let page = adw::PreferencesPage::new();
    page.set_vexpand(true);
    page.add(&about_group(&root));
    page.add(&datetime_group(&root));
    page.add(&region_group(&root));

    // 最下段に Ringo SPモード（AI エージェント向け拡張プロンプト集）を配置。
    let sp_group = adw::PreferencesGroup::builder()
        .title("Ringo SPモード")
        .description("搭載済みの AI エージェント（Codex・Claude Code・Antigravity）へ依頼して、この PC に合わせたハードウェア最適化や追加機能を拡張します。")
        .build();
    let sp_row = adw::ActionRow::builder()
        .title("Ringo SPモード（AI 拡張プロンプト）")
        .subtitle(crate::sp_mode::summary_subtitle())
        .activatable(true)
        .build();
    sp_row.set_subtitle_lines(0);
    sp_row.add_prefix(&gtk::Image::from_icon_name("preferences-system-symbolic"));
    let sp_pill = gtk::Label::new(Some("プロンプト集"));
    sp_pill.add_css_class("sp-prompt-pill");
    sp_pill.set_valign(gtk::Align::Center);
    sp_row.add_suffix(&sp_pill);
    let chevron = gtk::Image::from_icon_name("go-next-symbolic");
    chevron.set_pixel_size(14);
    chevron.add_css_class("settings-chevron");
    sp_row.add_suffix(&chevron);

    let sp_row_sub = sp_row.clone();
    let nav_push = nav_view.clone();
    let root_sp = root.clone();
    sp_row.connect_activated(move |_| {
        let row_cb = sp_row_sub.clone();
        let sp_page = crate::sp_mode::build_sp_mode_page(&nav_push, &root_sp, move || {
            row_cb.set_subtitle(&crate::sp_mode::summary_subtitle());
        });
        nav_push.push(&sp_page);
    });
    sp_group.add(&sp_row);
    page.add(&sp_group);

    let main_nav_page = adw::NavigationPage::builder()
        .tag("system-main")
        .title("システム")
        .child(&page)
        .build();
    nav_view.add(&main_nav_page);

    let sp_row_pop = sp_row.clone();
    nav_view.connect_popped(move |_, _| {
        sp_row_pop.set_subtitle(&crate::sp_mode::summary_subtitle());
    });

    root.append(&nav_view);
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_env_render_and_parse_roundtrip() {
        let rendered = render_locale_env_file("en_US.UTF-8", "en_US:en");
        assert!(rendered.contains("# Managed by Ringo System Settings\n"));
        assert!(rendered.contains("LANG=en_US.UTF-8\n"));
        assert!(rendered.contains("LANGUAGE=en_US:en\n"));
        for cat in LOCALE_CATEGORIES {
            assert!(rendered.contains(&format!("{cat}=en_US.UTF-8\n")));
        }
        assert_eq!(
            parse_locale_from_env_text(&rendered).as_deref(),
            Some("en_US.UTF-8")
        );
        assert_eq!(
            parse_locale_from_env_text("# LANG=en_US.UTF-8\nLANG=\"ja_JP.UTF-8\"\n").as_deref(),
            Some("ja_JP.UTF-8")
        );
        assert_eq!(parse_locale_from_env_text("# comment only\n\n"), None);
    }

    #[test]
    fn locale_and_keyboard_index_helpers() {
        assert_eq!(locale_choice_index("ja_JP.UTF-8"), 0);
        assert_eq!(locale_choice_index("en_US.UTF-8"), 1);
        assert_eq!(locale_choice_index("EN_GB.UTF-8"), 1);
        assert_eq!(locale_choice_index("C.UTF-8"), 0);

        assert_eq!(
            keyboard_choice_index_from_sources(&[("xkb".into(), "jp".into())]),
            Some(0)
        );
        assert_eq!(
            keyboard_choice_index_from_sources(&[("xkb".into(), "us".into())]),
            Some(1)
        );
        assert_eq!(
            keyboard_choice_index_from_sources(&[
                ("ibus".into(), "mozc".into()),
                ("xkb".into(), "us+intl".into()),
            ]),
            Some(1)
        );
        assert_eq!(
            keyboard_choice_index_from_sources(&[("xkb".into(), "de".into())]),
            None
        );

        assert_eq!(keyboard_choice_index_from_layout("jp"), 0);
        assert_eq!(keyboard_choice_index_from_layout("us"), 1);
        assert_eq!(keyboard_choice_index_from_layout("us,jp"), 1);
        assert_eq!(keyboard_choice_index_from_layout("us+intl"), 1);
    }

    #[test]
    fn rewrite_fcitx5_group_items_updates_keyboard_and_im_layouts() {
        let items = vec![
            ("keyboard-jp".to_string(), String::new()),
            ("mozc".to_string(), "jp".to_string()),
        ];
        assert_eq!(
            rewrite_fcitx5_group_items(&items, "us"),
            vec![
                ("keyboard-us".to_string(), String::new()),
                ("mozc".to_string(), "us".to_string()),
            ]
        );

        // Deduplicates multiple keyboard-* entries and preserves empty per-IM layout.
        let dup = vec![
            ("keyboard-jp".to_string(), String::new()),
            ("keyboard-us".to_string(), String::new()),
            ("mozc".to_string(), String::new()),
        ];
        assert_eq!(
            rewrite_fcitx5_group_items(&dup, "jp"),
            vec![
                ("keyboard-jp".to_string(), String::new()),
                ("mozc".to_string(), String::new()),
            ]
        );

        // Inserts keyboard-<layout> at index 0 when missing.
        let missing = vec![("mozc".to_string(), "jp".to_string())];
        assert_eq!(
            rewrite_fcitx5_group_items(&missing, "us"),
            vec![
                ("keyboard-us".to_string(), String::new()),
                ("mozc".to_string(), "us".to_string()),
            ]
        );
    }
}
