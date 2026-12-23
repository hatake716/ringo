//! 検索の供給源。Python 版 apps/spotlight/providers.py の Rust 移植。
//!
//! アプリ一覧 (.desktop) / D-Bus 検索プロバイダー / クイックアクション /
//! コマンド実行 (`> ...`) / 右クリック操作 (actions_for) を提供する。
//! 履歴は recent.rs、Music は music.rs、Web 候補は web.rs、質問は ask.rs。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gio::prelude::*;
use glib::Variant;

/// D-Bus の呼び出しが返らないと入力が溜まる。Overview と同じ体感速度のため
/// 短く切る (Python 版 DBUS_TIMEOUT_MS と同じ)。
const DBUS_TIMEOUT_MS: i32 = 3000;

/// システムのプロバイダー定義 (.search-provider.ini) の置き場。
/// 検査用に SPOTLIGHT_SEARCH_PROVIDER_DIR で差し替えられる。
pub const SYSTEM_PROVIDER_DIR: &str = "/run/current-system/sw/share/gnome-shell/search-providers";

pub const COMMAND_PREFIX: &str = ">";

/// 1 行。供給源が違ってもこの形に均して UI に渡す。
#[derive(Clone)]
pub struct Result {
    pub category: String,
    pub label: String,
    pub title: String,
    pub subtitle: String,
    /// `gio::Icon::to_string()` のシリアライズ文字列 (Send 安全)。
    pub gicon_str: Option<String>,
    /// D-Bus `GetResultMetas` の `"icon"` GVariant (`gio::Icon::deserialize` 用)。
    pub gicon_variant: Option<Variant>,
    pub icon_name: String,
    pub payload: Payload,
    /// 同区分内の並び順。小さいほど上。
    pub rank: i32,
    /// 区分ごとの件数制限から外すか (「アプリ」で全件を出すとき)。
    pub unlimited: bool,
    /// 行を開いたあとにウィンドウを閉じてよいか。
    pub closes_window: bool,
    /// アルバム画像として表示する URI (楽曲行だけ使う)。空ならアイコンのまま。
    pub artwork: String,
}

/// 行を開くための情報。供給源ごとに違う。
#[derive(Clone, Debug, PartialEq)]
pub enum Payload {
    App(String),
    Shell {
        bus_name: String,
        object_path: String,
        desktop_id: String,
        version: u32,
        id: String,
        terms: Vec<String>,
        clipboard: String,
    },
    Uri(String),
    Web(String),
    Command {
        argv: Vec<String>,
        runnable: bool,
    },
    SettingsPanel(String),
    DesktopApp(String),
    /// Music (cliamp) の行。{"kind":"track"|"playlist"|"music-control", ...}
    Music(serde_json::Value),
    /// 質問行。Enter で ask.rs が CLI へ送る。
    Ask(String),
}

/// 見出しと並び順 (Python 版 CATEGORY_ORDER / CATEGORY_LABELS と同じ)。
/// ここに無い区分は末尾に回る。
pub const CATEGORY_ORDER: &[&str] = &[
    "command",
    "recent-app",
    "recent-file",
    "app",
    "calculator",
    "music-track",
    "music-playlist",
    "action",
    "file",
    "setting",
    "web",
    "bookmark",
    "contact",
    "calendar",
    "clock",
    "weather",
    "character",
    "password",
    "software",
];

pub fn category_label(category: &str) -> String {
    let label = match category {
        "ask" => "質問",
        "command" => "コマンドを実行",
        "recent-app" => "よく使うアプリケーション",
        "recent-file" => "最近使ったファイル",
        "app" => "アプリケーション",
        "calculator" => "計算",
        "music-track" => "楽曲 · Music",
        "music-playlist" => "プレイリスト · Music",
        "action" => "クイックアクション",
        "file" => "ファイル",
        "setting" => "システム設定",
        "web" => "インターネット検索",
        "bookmark" => "ブックマークと履歴",
        "contact" => "連絡先",
        "calendar" => "カレンダー",
        "clock" => "時計",
        "weather" => "天気",
        "character" => "文字",
        "password" => "パスワードと鍵",
        "software" => "ソフトウェア",
        other => return other.to_string(),
    };
    label.to_string()
}

pub fn category_rank(category: &str) -> usize {
    CATEGORY_ORDER
        .iter()
        .position(|c| *c == category)
        .unwrap_or(CATEGORY_ORDER.len())
}

/// 区分順 → 区分内の rank 順 → タイトル順。
#[allow(dead_code)]
pub fn sort_results(results: &mut [Result]) {
    results.sort_by(|a, b| {
        category_rank(&a.category)
            .cmp(&category_rank(&b.category))
            .then(a.rank.cmp(&b.rank))
            .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
}

/// インストール済みアプリ (.desktop)。Overview では Shell 本体が一覧を持つ
/// ので検索プロバイダーが無く、このアプリ側で埋める。
#[derive(Clone)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub executable: String,
    pub keywords: Vec<String>,
    pub gicon_str: Option<String>,
}

/// Gio.AppInfo.get_all() 相当。GTK を初期化せずに呼べる (gio のみ)。
pub fn load_apps() -> Vec<AppEntry> {
    gio::AppInfo::all()
        .into_iter()
        .filter(|app| app.should_show())
        .map(|app| {
            let desktop = app.downcast_ref::<gio::DesktopAppInfo>();
            let gicon_str = app
                .icon()
                .and_then(|icon| IconExt::to_string(&icon))
                .map(|s| s.to_string());
            AppEntry {
                id: app.id().map(|s| s.to_string()).unwrap_or_default(),
                name: {
                    let name = app.display_name();
                    if name.is_empty() {
                        app.name().to_string()
                    } else {
                        name.to_string()
                    }
                },
                description: app.description().map(|s| s.to_string()).unwrap_or_default(),
                executable: app.executable().to_string_lossy().into_owned(),
                keywords: desktop
                    .map(|d| d.keywords().into_iter().map(|s| s.to_string()).collect())
                    .unwrap_or_default(),
                gicon_str,
            }
        })
        .collect()
}

/// 「アプリ」だけの入力のときは全件を並べる (Launchpad 相当)。
pub const LIST_ALL_QUERIES: &[&str] = &["アプリ", "app", "apps", "あぷり"];

/// 一致の質を順位に変える。小さいほど上 (Python 版 _score と同じ順序)。
pub fn app_score(
    name: &str,
    executable: &str,
    description: &str,
    keywords: &[String],
    query: &str,
    terms: &[String],
) -> Option<i32> {
    let name = name.to_lowercase();
    if name.is_empty() {
        return None;
    }
    if name == query {
        return Some(0);
    }
    if name.starts_with(query) {
        return Some(1);
    }
    if name.split_whitespace().any(|w| w.starts_with(query)) {
        return Some(2);
    }
    if name.contains(query) {
        return Some(3);
    }
    let exe = executable.to_lowercase();
    let exe_name = Path::new(&exe)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    if !exe.is_empty() && exe_name.contains(query) {
        return Some(4);
    }
    let mut haystack = vec![name.clone(), description.to_lowercase()];
    haystack.extend(keywords.iter().map(|k| k.to_lowercase()));
    let haystack = haystack.join(" ");
    if terms.iter().all(|t| haystack.contains(&t.to_lowercase())) {
        return Some(5);
    }
    None
}

pub fn search_apps(apps: &[AppEntry], query: &str) -> Vec<Result> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let terms: Vec<String> = query.split_whitespace().map(|s| s.to_string()).collect();

    if LIST_ALL_QUERIES.contains(&query.as_str()) {
        let mut ordered: Vec<&AppEntry> = apps.iter().collect();
        ordered.sort_by_key(|a| a.name.to_lowercase());
        return ordered
            .into_iter()
            .enumerate()
            .map(|(index, app)| Result {
                category: "app".into(),
                label: category_label("app"),
                title: app.name.clone(),
                subtitle: app.description.clone(),
                gicon_str: app.gicon_str.clone(),
                gicon_variant: None,
                icon_name: "application-x-executable-symbolic".into(),
                payload: Payload::App(app.id.clone()),
                rank: index as i32,
                unlimited: true,
                closes_window: true,
                artwork: String::new(),
            })
            .collect();
    }

    let mut found: Vec<Result> = apps
        .iter()
        .filter_map(|app| {
            app_score(
                &app.name,
                &app.executable,
                &app.description,
                &app.keywords,
                &query,
                &terms,
            )
            .map(|score| Result {
                category: "app".into(),
                label: category_label("app"),
                title: app.name.clone(),
                subtitle: app.description.clone(),
                gicon_str: app.gicon_str.clone(),
                gicon_variant: None,
                icon_name: "application-x-executable-symbolic".into(),
                payload: Payload::App(app.id.clone()),
                rank: score,
                unlimited: false,
                closes_window: true,
                artwork: String::new(),
            })
        })
        .collect();
    found.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    found
}

/// .search-provider.ini から読むプロバイダー定義。
#[derive(Clone, Debug)]
pub struct ShellProviderInfo {
    pub desktop_id: String,
    pub bus_name: String,
    pub object_path: String,
    pub version: u32,
}

fn provider_category(desktop_id: &str) -> Option<(&'static str, &'static str)> {
    match desktop_id {
        "org.gnome.Nautilus.desktop" => Some(("file", "ファイル")),
        "org.gnome.Calculator.desktop" => Some(("calculator", "計算")),
        "org.gnome.Settings.desktop" => Some(("setting", "システム設定")),
        "org.gnome.Contacts.desktop" => Some(("contact", "連絡先")),
        "org.gnome.Calendar.desktop" => Some(("calendar", "カレンダー")),
        "org.gnome.clocks.desktop" => Some(("clock", "時計")),
        "org.gnome.Weather.desktop" => Some(("weather", "天気")),
        "org.gnome.Characters.desktop" => Some(("character", "文字")),
        "org.gnome.seahorse.Application.desktop" => Some(("password", "パスワードと鍵")),
        "org.ringo.Software.desktop" | "org.gnome.Software.desktop" => Some(("software", "ソフトウェア")),
        "org.gnome.Epiphany.desktop" => Some(("bookmark", "ブックマークと履歴")),
        _ => None,
    }
}

pub fn provider_category_of(info: &ShellProviderInfo) -> &'static str {
    provider_category(&info.desktop_id)
        .map(|(cat, _)| cat)
        .unwrap_or("other")
}

fn provider_dir() -> PathBuf {
    std::env::var("SPOTLIGHT_SEARCH_PROVIDER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(SYSTEM_PROVIDER_DIR))
}

/// システムの search-providers/*.ini を読み込む。
pub fn load_shell_providers() -> Vec<ShellProviderInfo> {
    load_shell_providers_from(&provider_dir())
}

pub fn load_shell_providers_from(dir: &Path) -> Vec<ShellProviderInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut providers = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ini") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut desktop_id = String::new();
        let mut bus_name = String::new();
        let mut object_path = String::new();
        let mut version = 1u32;
        let mut in_section = false;
        for line in content.lines() {
            let line = line.trim();
            if line.starts_with('[') && line.ends_with(']') {
                in_section = line == "[Shell Search Provider]";
                continue;
            }
            if !in_section {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "DesktopId" => desktop_id = v.trim().to_string(),
                    "BusName" => bus_name = v.trim().to_string(),
                    "ObjectPath" => object_path = v.trim().to_string(),
                    "Version" => version = v.trim().parse().unwrap_or(1),
                    _ => {}
                }
            }
        }
        if desktop_id.is_empty() || bus_name.is_empty() || object_path.is_empty() {
            continue;
        }
        if provider_category(&desktop_id).is_none() {
            continue;
        }
        providers.push(ShellProviderInfo {
            desktop_id,
            bus_name,
            object_path,
            version,
        });
    }
    providers
}

/// 1 プロバイダーを叩いて結果行を作る。ワーカースレッドから呼ぶ。
pub fn shell_search(info: &ShellProviderInfo, terms: &[String]) -> Vec<Result> {
    let proxy = match gio::DBusProxy::for_bus_sync(
        gio::BusType::Session,
        gio::DBusProxyFlags::DO_NOT_LOAD_PROPERTIES | gio::DBusProxyFlags::DO_NOT_CONNECT_SIGNALS,
        None,
        &info.bus_name,
        &info.object_path,
        if info.version >= 2 {
            "org.gnome.Shell.SearchProvider2"
        } else {
            "org.gnome.Shell.SearchProvider"
        },
        gio::Cancellable::NONE,
    ) {
        Ok(proxy) => proxy,
        Err(_) => return Vec::new(),
    };

    let args = (terms.to_vec(),).to_variant();
    let Ok(reply) = proxy.call_sync(
        "GetInitialResultSet",
        Some(&args),
        gio::DBusCallFlags::NONE,
        DBUS_TIMEOUT_MS,
        gio::Cancellable::NONE,
    ) else {
        return Vec::new();
    };
    let Some((ids,)) = reply.get::<(Vec<String>,)>() else {
        return Vec::new();
    };
    if ids.is_empty() {
        return Vec::new();
    }
    let metas_wanted: Vec<String> = ids.into_iter().take(12).collect();

    let metas_reply = proxy.call_sync(
        "GetResultMetas",
        Some(&(metas_wanted.clone(),).to_variant()),
        gio::DBusCallFlags::NONE,
        DBUS_TIMEOUT_MS,
        gio::Cancellable::NONE,
    );
    let metas: Vec<HashMap<String, Variant>> = match metas_reply {
        Ok(metas) => metas
            .get::<(Vec<HashMap<String, Variant>>,)>()
            .map(|(m,)| m)
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    let (category, label) = provider_category(&info.desktop_id).unwrap_or(("other", "その他"));
    metas
        .into_iter()
        .enumerate()
        .filter_map(|(index, meta)| {
            let text = |key: &str| -> String {
                meta.get(key)
                    .and_then(|v| v.str().map(|s| s.to_string()))
                    .unwrap_or_default()
            };
            let identifier = meta
                .get("id")
                .and_then(|v| v.str().map(|s| s.to_string()))
                .or_else(|| metas_wanted.get(index).cloned())?;
            let title = {
                let n = text("name");
                if n.is_empty() {
                    identifier.clone()
                } else {
                    n
                }
            };
            let subtitle = text("description");
            let clipboard = text("clipboardText");

            // アイコンの渡し方は 3 通り:
            // 1. "icon" シリアライズ済み GIcon (GVariant)
            // 2. "gicon" GIcon 文字列
            // 3. "icon" アイコン名の文字列
            let mut gicon_variant: Option<Variant> = None;
            let mut gicon_str: Option<String> = None;
            let mut icon_name = "text-x-generic-symbolic".to_string();

            if let Some(icon_val) = meta.get("icon") {
                if let Some(s) = icon_val.str() {
                    if !s.is_empty() {
                        icon_name = s.to_string();
                    }
                } else {
                    gicon_variant = Some(icon_val.clone());
                }
            }
            if gicon_variant.is_none() {
                let serialized = text("gicon");
                if !serialized.is_empty() {
                    gicon_str = Some(serialized);
                }
            }

            Some(Result {
                category: category.to_string(),
                label: label.to_string(),
                title,
                subtitle,
                gicon_str,
                gicon_variant,
                icon_name,
                payload: Payload::Shell {
                    bus_name: info.bus_name.clone(),
                    object_path: info.object_path.clone(),
                    desktop_id: info.desktop_id.clone(),
                    version: info.version,
                    id: identifier,
                    terms: terms.to_vec(),
                    clipboard,
                },
                rank: index as i32,
                unlimited: false,
                closes_window: true,
                artwork: String::new(),
            })
        })
        .collect()
}

pub fn shell_activate(payload: &Payload) -> anyhow::Result<()> {
    let Payload::Shell {
        bus_name,
        object_path,
        desktop_id,
        version,
        id,
        terms,
        ..
    } = payload
    else {
        return Ok(());
    };
    if *version >= 2 {
        let proxy = gio::DBusProxy::for_bus_sync(
            gio::BusType::Session,
            gio::DBusProxyFlags::DO_NOT_LOAD_PROPERTIES
                | gio::DBusProxyFlags::DO_NOT_CONNECT_SIGNALS,
            None,
            bus_name,
            object_path,
            "org.gnome.Shell.SearchProvider2",
            gio::Cancellable::NONE,
        )?;
        let timestamp = ((glib::monotonic_time() / 1000) & 0xFFFF_FFFF) as u32;
        // org.gnome.Shell.SearchProvider2.ActivateResult(s id, as terms, u timestamp)
        let args = (id.as_str(), terms.clone(), timestamp).to_variant();
        proxy.call_sync(
            "ActivateResult",
            Some(&args),
            gio::DBusCallFlags::NONE,
            DBUS_TIMEOUT_MS,
            gio::Cancellable::NONE,
        )?;
    } else {
        launch_app(desktop_id)?;
    }
    Ok(())
}

// ---- コマンド実行 (`> ...`) -----------------------------------------------

/// シェル風の引用符 (シングル / ダブル / バックスラッシュ) を解釈して分割する。
/// 閉じられていない引用符があるときは None。
pub fn shlex_split(input: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    if let Some(&next) = chars.peek() {
                        if matches!(next, '"' | '\\' | '$' | '`') {
                            current.push(chars.next().unwrap());
                        } else {
                            current.push(c);
                        }
                    } else {
                        return None;
                    }
                } else {
                    current.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_token = true;
                }
                '\\' => {
                    let next = chars.next()?;
                    current.push(next);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                _ => {
                    current.push(c);
                    in_token = true;
                }
            },
            _ => unreachable!(),
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        args.push(current);
    }
    Some(args)
}

pub fn search_command(query: &str) -> Vec<Result> {
    let trimmed = query.trim();
    let Some(rest) = trimmed.strip_prefix(COMMAND_PREFIX) else {
        return Vec::new();
    };
    let command = rest.trim();
    if command.is_empty() {
        return Vec::new();
    }
    let Some(argv) = shlex_split(command) else {
        return Vec::new();
    };
    if argv.is_empty() {
        return Vec::new();
    }
    let executable = glib::find_program_in_path(&argv[0]);
    let (subtitle, runnable) = match executable {
        Some(path) => (path.to_string_lossy().into_owned(), true),
        None => ("コマンドが見つかりません".to_string(), false),
    };
    vec![Result {
        category: "command".into(),
        label: category_label("command"),
        title: command.to_string(),
        subtitle,
        gicon_str: None,
        gicon_variant: None,
        icon_name: "utilities-terminal-symbolic".into(),
        payload: Payload::Command { argv, runnable },
        rank: 0,
        unlimited: false,
        closes_window: true,
        artwork: String::new(),
    }]
}

pub fn activate_command(argv: &[String], runnable: bool) -> anyhow::Result<()> {
    if !runnable || argv.is_empty() {
        let name = argv.first().map(String::as_str).unwrap_or("");
        anyhow::bail!("コマンドが見つかりません: {name}");
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_activation_env(&mut cmd);
    // 子プロセスを独立セッションにして Spotlight 終了に巻き込まれないようにする。
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc_setsid();
                Ok(())
            });
        }
    }
    cmd.spawn()?;
    Ok(())
}

#[cfg(unix)]
fn libc_setsid() {
    extern "C" {
        fn setsid() -> i32;
    }
    unsafe {
        setsid();
    }
}

// ---- クイックアクション ----------------------------------------------------

const SETTINGS_PANELS: &[(&str, &str, &str)] = &[
    ("appearance", "外観を変更", "ダーク ライト 壁紙 テーマ appearance wallpaper"),
    ("sound", "サウンド設定を開く", "音量 マイク スピーカー sound volume"),
    ("display", "ディスプレイ設定を開く", "画面 解像度 モニター display"),
    ("wifi", "Wi-Fi 設定を開く", "無線 wifi wireless"),
    ("bluetooth", "Bluetooth 設定を開く", "接続 ペアリング bluetooth"),
    ("notifications", "通知設定を開く", "通知 バナー notification"),
];

pub const ABOUT_APP_ID: &str = "org.nixos.AboutThisComputer.desktop";

pub fn search_actions(terms: &[String]) -> Vec<Result> {
    const MUSIC_CONTROLS: &[(&str, &str, &str, &str)] = &[
        ("toggle", "Music：再生／一時停止", "再生 停止 play pause toggle", "media-playback-start-symbolic"),
        ("next", "Music：次の曲", "次 スキップ next skip", "media-skip-forward-symbolic"),
        ("prev", "Music：前の曲", "前 戻る previous prev", "media-skip-backward-symbolic"),
        ("stop", "Music：停止", "停止 stop", "media-playback-stop-symbolic"),
    ];

    let downloads = dirs_download();
    let mut entries: Vec<(String, String, &'static str, Payload)> = Vec::new();
    for (command, title, keywords, icon) in MUSIC_CONTROLS {
        entries.push((
            (*title).to_string(),
            format!("ミュージック 音楽 music {keywords}"),
            icon,
            Payload::Music(serde_json::json!({"kind": "music-control", "command": command})),
        ));
    }
    entries.push((
        "このコンピュータについて".into(),
        "システム情報 この Mac について about this computer スペック 仕様".into(),
        "computer-symbolic",
        Payload::DesktopApp(ABOUT_APP_ID.into()),
    ));
    entries.push((
        "ホームを開く".into(),
        "ホームフォルダー home".into(),
        "user-home-symbolic",
        Payload::Uri(path_to_uri(&dirs_home())),
    ));
    entries.push((
        "ダウンロードを開く".into(),
        "ダウンロード downloads".into(),
        "folder-download-symbolic",
        Payload::Uri(path_to_uri(&downloads)),
    ));
    for (panel, title, keywords) in SETTINGS_PANELS {
        entries.push((
            (*title).to_string(),
            (*keywords).to_string(),
            "emblem-system-symbolic",
            Payload::SettingsPanel((*panel).into()),
        ));
    }

    entries
        .into_iter()
        .filter(|(title, keywords, _, _)| {
            let haystack = format!("{title} {keywords}").to_lowercase();
            terms.iter().all(|t| haystack.contains(&t.to_lowercase()))
        })
        .enumerate()
        .map(|(index, (title, keywords, icon, payload))| {
            let is_music_control = matches!(
                &payload,
                Payload::Music(v) if v.get("kind").and_then(|k| k.as_str()) == Some("music-control")
            );
            Result {
                category: "action".into(),
                label: category_label("action"),
                title,
                subtitle: keywords.split(' ').next().unwrap_or_default().to_string(),
                gicon_str: None,
                gicon_variant: None,
                icon_name: icon.to_string(),
                rank: index as i32,
                unlimited: terms.is_empty(),
                // Python 版 QuickActionProvider と同じ: Music 操作だけは窓を閉じない。
                closes_window: !is_music_control,
                artwork: String::new(),
                payload,
            }
        })
        .collect()
}

// ---- 起動・右クリック操作 (actions_for) ------------------------------------

pub struct Action {
    pub label: String,
    pub closes_window: bool,
    pub run: Box<dyn Fn() -> anyhow::Result<()>>,
}

fn gdk_launch_context() -> Option<gtk::gdk::AppLaunchContext> {
    use gtk::prelude::DisplayExt;
    gtk::gdk::Display::default().map(|d| d.app_launch_context())
}

/// 現在の Wayland フォーカス面と直近入力シリアルに紐づく xdg_activation_v1 トークンを取得する。
pub fn activation_token(info: Option<&gio::AppInfo>) -> Option<String> {
    let ctx = gdk_launch_context()?;
    ctx.startup_notify_id(info, &[])
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

/// `AppInfo::launch` / `launch_action` / `launch_default_for_uri` 用の `AppLaunchContext`。
/// `StartupNotify=true` でない `.desktop` に対しても `XDG_ACTIVATION_TOKEN` を引き渡す。
pub fn launch_context_for_desktop(
    app: Option<&gio::DesktopAppInfo>,
) -> Option<gtk::gdk::AppLaunchContext> {
    let ctx = gdk_launch_context()?;
    let needs_explicit_env = app.map(|a| !a.boolean("StartupNotify")).unwrap_or(true);
    if needs_explicit_env {
        let info = app.map(|a| a.upcast_ref::<gio::AppInfo>());
        if let Some(tok) = ctx.startup_notify_id(info, &[]).filter(|s| !s.is_empty()) {
            ctx.setenv("XDG_ACTIVATION_TOKEN", tok.as_str());
            ctx.setenv("DESKTOP_STARTUP_ID", tok.as_str());
        }
    }
    Some(ctx)
}

/// `Command::new(...)` で起動する外部プロセスへ Wayland アクティベーショントークンを渡す。
pub fn apply_activation_env(cmd: &mut Command) {
    if let Some(tok) = activation_token(gio::AppInfo::NONE) {
        cmd.env("XDG_ACTIVATION_TOKEN", &tok)
            .env("DESKTOP_STARTUP_ID", &tok);
    }
}

pub fn launch_uri(uri: &str) -> anyhow::Result<()> {
    let ctx = launch_context_for_desktop(None);
    gio::AppInfo::launch_default_for_uri(uri, ctx.as_ref())?;
    Ok(())
}

pub fn launch_app(desktop_id: &str) -> anyhow::Result<()> {
    let app = gio::DesktopAppInfo::new(desktop_id)
        .ok_or_else(|| anyhow::anyhow!("アプリが見つかりません: {desktop_id}"))?;
    let ctx = launch_context_for_desktop(Some(&app));
    app.launch(&[], ctx.as_ref())?;
    crate::recent::record_app_launch(desktop_id);
    Ok(())
}

pub fn launch_about_or_settings(desktop_id: &str) -> anyhow::Result<()> {
    if desktop_id != ABOUT_APP_ID {
        anyhow::bail!("起動を許可していません: {desktop_id}");
    }
    if gio::DesktopAppInfo::new(desktop_id).is_some() {
        launch_app(desktop_id)
    } else {
        let command = std::env::var("NIXOS_SYSTEM_SETTINGS")
            .unwrap_or_else(|_| "nixos-system-settings".to_string());
        let mut cmd = Command::new(command);
        cmd.arg("--panel").arg("system");
        apply_activation_env(&mut cmd);
        cmd.spawn()?;
        Ok(())
    }
}

pub fn open_new_window(desktop_id: &str) -> anyhow::Result<()> {
    let app = gio::DesktopAppInfo::new(desktop_id)
        .ok_or_else(|| anyhow::anyhow!("アプリが見つかりません: {desktop_id}"))?;
    let ctx = launch_context_for_desktop(Some(&app));
    if app.list_actions().iter().any(|a| a.as_str() == "new-window") {
        app.launch_action("new-window", ctx.as_ref());
        return Ok(());
    }
    app.launch(&[], ctx.as_ref())?;
    Ok(())
}

pub fn copy_to_clipboard(text: &str) -> anyhow::Result<()> {
    use gtk::prelude::DisplayExt;
    let display = gtk::gdk::Display::default()
        .ok_or_else(|| anyhow::anyhow!("クリップボードを使えません"))?;
    display.clipboard().set_text(text);
    Ok(())
}

pub fn reveal_in_file_manager(uri: &str) -> anyhow::Result<()> {
    let dbus_res = (|| -> anyhow::Result<()> {
        let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let startup_id = activation_token(gio::AppInfo::NONE).unwrap_or_default();
        let args = (vec![uri.to_string()], startup_id).to_variant();
        conn.call_sync(
            Some("org.freedesktop.FileManager1"),
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1",
            "ShowItems",
            Some(&args),
            None,
            gio::DBusCallFlags::NONE,
            DBUS_TIMEOUT_MS,
            gio::Cancellable::NONE,
        )?;
        Ok(())
    })();
    if dbus_res.is_ok() {
        return Ok(());
    }
    let target = gio::File::for_uri(uri)
        .path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| uri.to_string());
    let mut cmd = Command::new("files-rs");
    cmd.arg("--select").arg(target);
    apply_activation_env(&mut cmd);
    cmd.spawn()?;
    Ok(())
}

pub fn open_containing_folder(uri: &str) -> anyhow::Result<()> {
    let file = gio::File::for_uri(uri);
    let parent = file
        .parent()
        .ok_or_else(|| anyhow::anyhow!("親フォルダーがありません"))?;
    launch_uri(&parent.uri())
}

const FAVORITES_SCHEMA: &str = "org.gnome.shell";
const FAVORITES_KEY: &str = "favorite-apps";

fn favorites_settings() -> Option<gio::Settings> {
    let source = gio::SettingsSchemaSource::default()?;
    source.lookup(FAVORITES_SCHEMA, true)?;
    Some(gio::Settings::new(FAVORITES_SCHEMA))
}

pub fn is_favorite(desktop_id: &str) -> bool {
    let Some(settings) = favorites_settings() else {
        return false;
    };
    settings
        .strv(FAVORITES_KEY)
        .iter()
        .any(|s| s.as_str() == desktop_id)
}

fn add_to_favorites(desktop_id: &str) -> anyhow::Result<()> {
    let settings =
        favorites_settings().ok_or_else(|| anyhow::anyhow!("Dock の設定が見つかりません"))?;
    let mut favs: Vec<String> = settings
        .strv(FAVORITES_KEY)
        .into_iter()
        .map(|s| s.to_string())
        .collect();
    if favs.iter().any(|s| s == desktop_id) {
        return Ok(());
    }
    favs.push(desktop_id.to_string());
    let refs: Vec<&str> = favs.iter().map(String::as_str).collect();
    settings.set_strv(FAVORITES_KEY, refs)?;
    Ok(())
}

fn remove_from_favorites(desktop_id: &str) -> anyhow::Result<()> {
    let settings =
        favorites_settings().ok_or_else(|| anyhow::anyhow!("Dock の設定が見つかりません"))?;
    let favs: Vec<String> = settings
        .strv(FAVORITES_KEY)
        .into_iter()
        .map(|s| s.to_string())
        .filter(|s| s != desktop_id)
        .collect();
    let refs: Vec<&str> = favs.iter().map(String::as_str).collect();
    settings.set_strv(FAVORITES_KEY, refs)?;
    Ok(())
}

/// その行で使える操作一覧 (Python 版 actions_for と同一)。
pub fn actions_for(result: &Result) -> Vec<Action> {
    match &result.payload {
        Payload::App(desktop_id) => {
            let id = desktop_id.clone();
            let id_new = desktop_id.clone();
            let mut actions = vec![
                Action {
                    label: "開く".into(),
                    closes_window: true,
                    run: Box::new(move || launch_app(&id)),
                },
                Action {
                    label: "新しいウィンドウで開く".into(),
                    closes_window: true,
                    run: Box::new(move || open_new_window(&id_new)),
                },
            ];
            if let Some(app) = gio::DesktopAppInfo::new(desktop_id) {
                for name in app.list_actions() {
                    if name.as_str() == "new-window" {
                        continue;
                    }
                    let label = app
                        .action_name(&name)
                        .to_string();
                    let label = if label.is_empty() {
                        name.to_string()
                    } else {
                        label
                    };
                    let app_clone = app.clone();
                    let action_name = name.to_string();
                    actions.push(Action {
                        label,
                        closes_window: true,
                        run: Box::new(move || {
                            let ctx = launch_context_for_desktop(Some(&app_clone));
                            app_clone.launch_action(&action_name, ctx.as_ref());
                            Ok(())
                        }),
                    });
                }
            }
            let id_fav = desktop_id.clone();
            if is_favorite(desktop_id) {
                actions.push(Action {
                    label: "Dock から削除".into(),
                    closes_window: false,
                    run: Box::new(move || remove_from_favorites(&id_fav)),
                });
            } else {
                actions.push(Action {
                    label: "Dock に追加".into(),
                    closes_window: false,
                    run: Box::new(move || add_to_favorites(&id_fav)),
                });
            }
            let title = result.title.clone();
            actions.push(Action {
                label: "名前をコピー".into(),
                closes_window: false,
                run: Box::new(move || copy_to_clipboard(&title)),
            });
            actions
        }
        Payload::Uri(uri) => {
            let uri_open = uri.clone();
            let mut actions = vec![Action {
                label: "開く".into(),
                closes_window: true,
                run: Box::new(move || launch_uri(&uri_open)),
            }];
            if uri.starts_with("file://") {
                let path = gio::File::for_uri(uri)
                    .path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| uri.clone());
                let uri_reveal = uri.clone();
                let uri_parent = uri.clone();
                actions.push(Action {
                    label: "ファイルマネージャーで表示".into(),
                    closes_window: true,
                    run: Box::new(move || reveal_in_file_manager(&uri_reveal)),
                });
                actions.push(Action {
                    label: "親フォルダーを開く".into(),
                    closes_window: true,
                    run: Box::new(move || open_containing_folder(&uri_parent)),
                });
                actions.push(Action {
                    label: "パスをコピー".into(),
                    closes_window: false,
                    run: Box::new(move || copy_to_clipboard(&path)),
                });
            } else {
                let uri_copy = uri.clone();
                actions.push(Action {
                    label: "場所をコピー".into(),
                    closes_window: false,
                    run: Box::new(move || copy_to_clipboard(&uri_copy)),
                });
            }
            actions
        }
        Payload::Web(url) => {
            let url_open = url.clone();
            let url_copy = url.clone();
            vec![
                Action {
                    label: "ブラウザーで開く".into(),
                    closes_window: true,
                    run: Box::new(move || launch_uri(&url_open)),
                },
                Action {
                    label: "リンクをコピー".into(),
                    closes_window: false,
                    run: Box::new(move || copy_to_clipboard(&url_copy)),
                },
            ]
        }
        Payload::Command { argv, runnable } => {
            let argv_run = argv.clone();
            let runnable_flag = *runnable;
            let cmd_copy = result.title.clone();
            vec![
                Action {
                    label: "実行".into(),
                    closes_window: true,
                    run: Box::new(move || activate_command(&argv_run, runnable_flag)),
                },
                Action {
                    label: "コマンドをコピー".into(),
                    closes_window: false,
                    run: Box::new(move || copy_to_clipboard(&cmd_copy)),
                },
            ]
        }
        Payload::Shell { id, clipboard, .. } => {
            let mut actions = Vec::new();
            if !clipboard.is_empty() {
                let text = clipboard.clone();
                actions.push(Action {
                    label: "結果をコピー".into(),
                    closes_window: false,
                    run: Box::new(move || copy_to_clipboard(&text)),
                });
            }
            if id.starts_with("file://") {
                let path = gio::File::for_uri(id)
                    .path()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| id.clone());
                let uri_reveal = id.clone();
                let uri_parent = id.clone();
                actions.push(Action {
                    label: "ファイルマネージャーで表示".into(),
                    closes_window: true,
                    run: Box::new(move || reveal_in_file_manager(&uri_reveal)),
                });
                actions.push(Action {
                    label: "親フォルダーを開く".into(),
                    closes_window: true,
                    run: Box::new(move || open_containing_folder(&uri_parent)),
                });
                actions.push(Action {
                    label: "パスをコピー".into(),
                    closes_window: false,
                    run: Box::new(move || copy_to_clipboard(&path)),
                });
            }
            let title = result.title.clone();
            actions.push(Action {
                label: "名前をコピー".into(),
                closes_window: false,
                run: Box::new(move || copy_to_clipboard(&title)),
            });
            actions
        }
        _ => {
            let title = result.title.clone();
            vec![Action {
                label: "名前をコピー".into(),
                closes_window: false,
                run: Box::new(move || copy_to_clipboard(&title)),
            }]
        }
    }
}

fn dirs_home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".to_string())
}

/// GLib.getUserSpecialDir(DIRECTORY_DOWNLOAD)。XDG の user-dirs.dirs を読む。
fn dirs_download() -> String {
    let config =
        std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{}/.config", dirs_home()));
    let path = format!("{config}/user-dirs.dirs");
    if let Ok(text) = std::fs::read_to_string(&path) {
        for line in text.lines() {
            if let Some(value) = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=") {
                let value = value.trim_matches('"').replace("$HOME", &dirs_home());
                if std::path::Path::new(&value).is_dir() {
                    return value;
                }
            }
        }
    }
    let fallback = format!("{}/Downloads", dirs_home());
    if std::path::Path::new(&fallback).is_dir() {
        fallback
    } else {
        dirs_home()
    }
}

fn path_to_uri(path: &str) -> String {
    gio::File::for_path(path).uri().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, exe: &str, description: &str, keywords: &[&str]) -> AppEntry {
        AppEntry {
            id: format!("{name}.desktop"),
            name: name.into(),
            description: description.into(),
            executable: exe.into(),
            keywords: keywords.iter().map(|k| k.to_string()).collect(),
            gicon_str: None,
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn app_score_orders_prefix_first() {
        let apps = vec![
            app("Terminal", "/bin/terminal", "端末", &[]),
            app("Gatter", "/bin/gatter", "ter を含む説明", &[]),
        ];
        let results = search_apps(&apps, "ter");
        assert_eq!(results[0].title, "Terminal");
        assert_eq!(results[0].rank, 1);
        assert_eq!(results[1].rank, 3);
    }

    #[test]
    fn app_score_exact_and_word_prefix() {
        assert_eq!(
            app_score("Files", "", "", &[], "files", &s(&["files"])),
            Some(0)
        );
        assert_eq!(
            app_score("Files", "", "", &[], "file", &s(&["file"])),
            Some(1)
        );
        assert_eq!(
            app_score("Web Browser", "", "", &[], "br", &s(&["br"])),
            Some(2)
        );
        assert_eq!(
            app_score("Web Browser", "", "", &[], "browse", &s(&["browse"])),
            Some(2)
        );
        assert_eq!(
            app_score("Web Browser", "", "", &[], "row", &s(&["row"])),
            Some(3)
        );
        assert_eq!(
            app_score(
                "ファイル",
                "/nix/store/x-nautilus",
                "",
                &[],
                "nautilus",
                &s(&["nautilus"])
            ),
            Some(4)
        );
        assert_eq!(
            app_score(
                "設定",
                "",
                "システムと環境の設定",
                &s(&[".preferences"]),
                "設定 環境",
                &s(&["設定", "環境"])
            ),
            Some(5)
        );
        assert_eq!(
            app_score(
                "設定",
                "",
                "システムの設定",
                &s(&[".preferences"]),
                "設定 環境",
                &s(&["設定", "環境"])
            ),
            None
        );
        assert_eq!(
            app_score("Files", "", "", &[], "zzz", &s(&["zzz"])),
            None
        );
    }

    #[test]
    fn all_apps_query_lists_everything_sorted() {
        let apps = vec![app("Zeta", "", "", &[]), app("alpha", "", "", &[])];
        for query in LIST_ALL_QUERIES {
            let results = search_apps(&apps, query);
            assert_eq!(results.len(), 2, "{query}");
            assert!(results.iter().all(|r| r.unlimited));
            assert_eq!(results[0].title, "alpha");
            assert_eq!(results[1].title, "Zeta");
        }
        let apps2 = vec![app("アプリとカスタマイズ", "", "", &[])];
        assert_eq!(search_apps(&apps2, "アプリと").len(), 1);
    }

    #[test]
    fn provider_ini_parsing() {
        let dir = std::env::temp_dir().join(format!("spotlight-rs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("org.gnome.Calculator-search-provider.ini"),
            "[Shell Search Provider]\nDesktopId=org.gnome.Calculator.desktop\nBusName=org.gnome.Calculator.SearchProvider\nObjectPath=/org/gnome/Calculator/SearchProvider\nVersion=2\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("foo.ini"),
            "[Shell Search Provider]\nDesktopId=foo.desktop\nBusName=Foo\nObjectPath=/Foo\n",
        )
        .unwrap();
        let providers = load_shell_providers_from(&dir);
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].bus_name, "org.gnome.Calculator.SearchProvider");
        assert_eq!(
            providers[0].object_path,
            "/org/gnome/Calculator/SearchProvider"
        );
        assert_eq!(providers[0].version, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn category_order_puts_app_first() {
        let mut results = vec![
            Result {
                category: "software".into(),
                label: String::new(),
                title: "s".into(),
                subtitle: String::new(),
                gicon_str: None,
                gicon_variant: None,
                icon_name: String::new(),
                payload: Payload::Uri("x".into()),
                rank: 0,
                unlimited: false,
                closes_window: true,
                artwork: String::new(),
            },
            Result {
                category: "calculator".into(),
                label: String::new(),
                title: "c".into(),
                subtitle: String::new(),
                gicon_str: None,
                gicon_variant: None,
                icon_name: String::new(),
                payload: Payload::Uri("x".into()),
                rank: 0,
                unlimited: false,
                closes_window: true,
                artwork: String::new(),
            },
            Result {
                category: "app".into(),
                label: String::new(),
                title: "a".into(),
                subtitle: String::new(),
                gicon_str: None,
                gicon_variant: None,
                icon_name: String::new(),
                payload: Payload::Uri("x".into()),
                rank: 9,
                unlimited: false,
                closes_window: true,
                artwork: String::new(),
            },
        ];
        sort_results(&mut results);
        assert_eq!(
            results
                .iter()
                .map(|r| r.category.as_str())
                .collect::<Vec<_>>(),
            vec!["app", "calculator", "software"]
        );
    }

    #[test]
    fn quick_actions_match_all_terms_and_close_flags() {
        let hits = search_actions(&["wifi".to_string()]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Wi-Fi 設定を開く");
        assert!(hits[0].closes_window);

        let music_hits = search_actions(&["music".to_string(), "next".to_string()]);
        assert_eq!(music_hits.len(), 1);
        assert!(!music_hits[0].closes_window);

        assert_eq!(
            search_actions(&["wifi".to_string(), "bluetooth".to_string()]).len(),
            0
        );
        let all = search_actions(&[]);
        assert!(all.iter().all(|r| r.unlimited));
        assert!(all.iter().any(|r| r.title == "このコンピュータについて"));
    }

    #[test]
    fn shlex_and_command_provider() {
        assert_eq!(
            shlex_split("echo \"hello world\" 'foo bar'"),
            Some(vec!["echo".into(), "hello world".into(), "foo bar".into()])
        );
        assert_eq!(shlex_split("echo \"unterminated"), None);
        assert!(search_command("ls").is_empty());
        assert!(search_command(">").is_empty());
        let hits = search_command("> sh -c 'echo hi'");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].category, "command");
        assert_eq!(hits[0].title, "sh -c 'echo hi'");
    }

    #[test]
    fn actions_for_shell_clipboard_and_file() {
        let calc = Result {
            category: "calculator".into(),
            label: "計算".into(),
            title: "2 + 2 = 4".into(),
            subtitle: String::new(),
            gicon_str: None,
            gicon_variant: None,
            icon_name: String::new(),
            payload: Payload::Shell {
                bus_name: "b".into(),
                object_path: "/p".into(),
                desktop_id: "org.gnome.Calculator.desktop".into(),
                version: 2,
                id: "4".into(),
                terms: vec!["2+2".into()],
                clipboard: "4".into(),
            },
            rank: 0,
            unlimited: false,
            closes_window: true,
            artwork: String::new(),
        };
        let labels: Vec<String> = actions_for(&calc).into_iter().map(|a| a.label).collect();
        assert_eq!(labels, vec!["結果をコピー", "名前をコピー"]);
    }

    #[test]
    fn activation_helpers_fall_back_safely_without_display() {
        assert!(activation_token(gio::AppInfo::NONE).is_none());
        assert!(launch_context_for_desktop(None).is_none());
        let mut cmd = Command::new("true");
        apply_activation_env(&mut cmd);
    }
}
