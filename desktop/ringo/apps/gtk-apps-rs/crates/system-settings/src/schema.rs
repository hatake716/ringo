//! Category definitions, sidebar order, search aliases, and state persistence.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug)]
pub struct StrChoice {
    pub value: &'static str,
    pub label: &'static str,
}

#[derive(Clone, Debug)]
pub enum RowDef {
    Bool {
        schema: &'static str,
        key: &'static str,
        title: &'static str,
        subtitle: Option<&'static str>,
    },
    Enum {
        schema: &'static str,
        key: &'static str,
        title: &'static str,
        subtitle: Option<&'static str>,
        choices: &'static [StrChoice],
    },
    Range {
        schema: &'static str,
        key: &'static str,
        title: &'static str,
        subtitle: Option<&'static str>,
        lo: f64,
        hi: f64,
        step: f64,
        digits: u32,
    },
    Int {
        schema: &'static str,
        key: &'static str,
        title: &'static str,
        subtitle: Option<&'static str>,
        lo: f64,
        hi: f64,
        step: f64,
    },
}

#[derive(Clone, Debug)]
pub struct GroupDef {
    pub title: &'static str,
    pub description: Option<&'static str>,
    pub rows: &'static [RowDef],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomPageKind {
    Accounts,
    Printers,
    Applications,
    Wifi,
    Bluetooth,
    Network,
    Appearance,
    MenuBar,
    AppNotifications,
    Sound,
    Displays,
    Keyboard,
    System,
    SoftwareUpdate,
    Power,
}

#[derive(Clone, Debug)]
pub enum PanelContent {
    Groups(&'static [GroupDef]),
    Custom(CustomPageKind),
}

#[derive(Clone, Debug)]
pub struct PanelDef {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub content: PanelContent,
}

pub const INITIAL_PANEL: &str = "appearance";

pub const SIDEBAR_ORDER: &[&str] = &[
    "wifi",
    "bluetooth",
    "network",
    "notifications",
    "app-notifications",
    "sound",
    "system",
    "software-update",
    "appearance",
    "control-center",
    "accessibility",
    "desktop",
    "display",
    "lock-screen",
    "privacy",
    "online-accounts",
    "keyboard",
    "mouse",
    "trackpad",
    "printers",
    "power",
    "applications",
];

pub fn search_aliases(panel_id: &str) -> &'static str {
    match panel_id {
        "appearance" => "ダーク ライト 自動 テーマ 壁紙 wallpaper dark light auto 透明度 透過 Liquid Glass アクセントカラー 手動 カラーコード neovim colorscheme アプリアイコン アイコン ピクセルアート ドット絵 16bit icon pixel art キャッシュ 削除 解放 cache clear",
        "control-center" => "メニューバー 時計 秒 曜日 バッテリー 残量 ノッチ notch ぼかし ガラス blur Liquid Glass モニター タブ ダッシュボード トレイ リセット clock battery",
        "desktop" => "ドック 拡大 倍率 アイコン ズーム magnification zoom dock",
        "display" | "displays" => "画面 解像度 拡大 縮小 モニター resolution display 配置 ドラッグ 位置 並び替え マルチモニター 4台",
        "sound" => "音量 入力 出力 マイク スピーカー 詳細 デバイス 構成 プロファイル ポート アプリ 警告音 ベル サウンドテーマ 効果音 volume microphone profile alert bell",
        "wifi" => "無線 インターネット wifi wireless",
        "network" => "有線 インターネット 接続 IP DNS ethernet",
        "bluetooth" => "ワイヤレス ペアリング Bluetooth 詳細設定 アダプタ 検出 信頼 ブロック 名前変更 MAC アドレス rfkill スキャン LE Classic",
        "notifications" => "通知 バナー notification",
        "applications" => "既定 アプリ 権限 バックグラウンド 自動起動 通知 カメラ マイク 位置情報 default apps background autostart notifications",
        "system" => "一般 バージョン メモリ CPU ストレージ 地域 言語 キーボード 配列 日本語 英語 about language keyboard layout locale SPモード SP mode 8GB 省メモリ 拡張機能 Dropbox Google Drive Steam VM Strata Sunshine Tailscale GPU ROCm RAID ファイル共有",
        "software-update" => "ソフトウェアアップデート アップデート 更新 software update upgrade flatpak nixpkgs home-manager flake ringo 独自パッケージ 一括 rebuild switch",
        "keyboard" => "キーボード 入力 リピート 連続入力 ショートカット キーバインド shortcut keybinding omarchy キーボード配列 配列 日本語 英語 JIS US layout",
        "power" => "電源 バッテリー 省電力 明るさ 輝度 ディスプレイ 詳細設定 battery brightness display",
        "printers" => "印刷 プリンタ プリンター printer 追加 検出 用紙 ドライバ PPD 両面 CUPS",
        "online-accounts" => "オンラインアカウント Google Nextcloud Microsoft Exchange IMAP SMTP WebDAV Kerberos アカウント 追加 削除 ログイン online accounts",
        _ => "",
    }
}

pub const PANELS: &[PanelDef] = &[
    PanelDef {
        id: "online-accounts",
        title: "オンラインアカウント",
        icon: "ringo-settings-online-accounts",
        content: PanelContent::Custom(CustomPageKind::Accounts),
    },
    PanelDef {
        id: "printers",
        title: "プリンター",
        icon: "ringo-settings-printers",
        content: PanelContent::Custom(CustomPageKind::Printers),
    },
    PanelDef {
        id: "applications",
        title: "アプリケーション",
        icon: "ringo-settings-applications",
        content: PanelContent::Custom(CustomPageKind::Applications),
    },
    PanelDef {
        id: "wifi",
        title: "Wi-Fi",
        icon: "ringo-settings-wifi",
        content: PanelContent::Custom(CustomPageKind::Wifi),
    },
    PanelDef {
        id: "bluetooth",
        title: "Bluetooth",
        icon: "ringo-settings-bluetooth",
        content: PanelContent::Custom(CustomPageKind::Bluetooth),
    },
    PanelDef {
        id: "network",
        title: "ネットワーク",
        icon: "ringo-settings-network",
        content: PanelContent::Custom(CustomPageKind::Network),
    },
    PanelDef {
        id: "appearance",
        title: "外観",
        icon: "ringo-settings-background",
        content: PanelContent::Custom(CustomPageKind::Appearance),
    },
    PanelDef {
        id: "control-center",
        title: "メニューバー",
        icon: "ringo-settings-system",
        content: PanelContent::Custom(CustomPageKind::MenuBar),
    },
    PanelDef {
        id: "desktop",
        title: "デスクトップと Dock",
        icon: "ringo-settings-multitasking",
        content: PanelContent::Groups(&[
            GroupDef {
                title: "ウィンドウ",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.mutter",
                        key: "attach-modal-dialogs",
                        title: "ダイアログを親ウィンドウに固定",
                        subtitle: Some("macOS のシート風の配置設定（Ringo シェルでは未適用の互換キー）"),
                    },
                    RowDef::Bool {
                        schema: "org.gnome.mutter",
                        key: "edge-tiling",
                        title: "画面の端でウィンドウを並べる",
                        subtitle: Some("Ringo シェルでは独自のタイリング設定を使用（互換キー）"),
                    },
                    RowDef::Bool {
                        schema: "org.ringo.shell.extensions.desktop",
                        key: "tiling-window-mode",
                        title: "タイリングウィンドウモード",
                        subtitle: Some("1 枚なら最大化、複数なら Ringo シェルで重なりなく自動配置"),
                    },
                    RowDef::Enum {
                        schema: "org.gnome.desktop.wm.preferences",
                        key: "focus-mode",
                        title: "ウィンドウの選び方",
                        subtitle: Some("Ringo シェルではクリックでフォーカス固定（互換キー）"),
                        choices: &[
                            StrChoice { value: "click", label: "クリックで選ぶ" },
                            StrChoice { value: "sloppy", label: "カーソルを載せると選ぶ" },
                            StrChoice { value: "mouse", label: "カーソルを載せると選ぶ (外すと解除)" },
                        ],
                    },
                ],
            },
            GroupDef {
                title: "Dock",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.ringo.shell.extensions.desktop",
                        key: "dock-visible",
                        title: "Dock を表示する",
                        subtitle: None,
                    },
                    RowDef::Bool {
                        schema: "org.ringo.shell.extensions.desktop",
                        key: "dock-autohide",
                        title: "Dock を自動的に表示/非表示",
                        subtitle: Some("使わない間は隠し、画面下端で表示"),
                    },
                    RowDef::Range {
                        schema: "org.ringo.shell.extensions.desktop",
                        key: "dock-magnification-scale",
                        title: "アイコンの拡大倍率",
                        subtitle: Some("ポインタを寄せたときの倍率 (1.00 で拡大しない)"),
                        lo: 1.0,
                        hi: 3.0,
                        step: 0.05,
                        digits: 2,
                    },
                    RowDef::Range {
                        schema: "org.ringo.shell.extensions.liquid-glass",
                        key: "dock-tint-strength",
                        title: "Dock の透明度（色合いの強さ）",
                        subtitle: Some("0.00 で透明、1.00 で色付き（外観の「透明度」とも連動）"),
                        lo: 0.0,
                        hi: 1.0,
                        step: 0.05,
                        digits: 2,
                    },
                ],
            },
            GroupDef {
                title: "Space",
                description: Some("GNOME / Mutter 互換キーです（Ringo シェルでは全モニター共通でスペース数を自動管理します）"),
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.mutter",
                        key: "workspaces-only-on-primary",
                        title: "Space はメインの画面だけ",
                        subtitle: None,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.mutter",
                        key: "dynamic-workspaces",
                        title: "Space を自動で増やす",
                        subtitle: Some("Ringo シェルでは常に自動管理"),
                    },
                ],
            },
        ]),
    },
    PanelDef {
        id: "accessibility",
        title: "アクセシビリティ",
        icon: "ringo-settings-accessibility",
        content: PanelContent::Groups(&[
            GroupDef {
                title: "表示",
                description: None,
                rows: &[
                    RowDef::Range {
                        schema: "org.gnome.desktop.interface",
                        key: "text-scaling-factor",
                        title: "文字の大きさ",
                        subtitle: Some("1.0 が標準"),
                        lo: 0.5,
                        hi: 2.0,
                        step: 0.05,
                        digits: 2,
                    },
                    RowDef::Enum {
                        schema: "org.gnome.desktop.interface",
                        key: "font-antialiasing",
                        title: "文字の輪郭",
                        subtitle: Some("この環境は macOS 風の設定に合わせてある"),
                        choices: &[
                            StrChoice { value: "grayscale", label: "グレースケール" },
                            StrChoice { value: "rgba", label: "サブピクセル" },
                            StrChoice { value: "none", label: "なし" },
                        ],
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.a11y.interface",
                        key: "high-contrast",
                        title: "コントラストを上げる",
                        subtitle: None,
                    },
                    RowDef::Int {
                        schema: "org.gnome.desktop.interface",
                        key: "cursor-size",
                        title: "ポインタの大きさ",
                        subtitle: None,
                        lo: 16.0,
                        hi: 128.0,
                        step: 8.0,
                    },
                ],
            },
            GroupDef {
                title: "動き",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.desktop.interface",
                        key: "enable-animations",
                        title: "アニメーション",
                        subtitle: Some("切ると画面の動きを減らせる"),
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.interface",
                        key: "cursor-blink",
                        title: "文字カーソルを点滅させる",
                        subtitle: None,
                    },
                ],
            },
        ]),
    },
    PanelDef {
        id: "notifications",
        title: "通知",
        icon: "ringo-settings-notifications",
        content: PanelContent::Groups(&[GroupDef {
            title: "通知",
            description: None,
            rows: &[
                RowDef::Bool {
                    schema: "org.gnome.desktop.notifications",
                    key: "show-banners",
                    title: "通知を画面に出す",
                    subtitle: None,
                },
                RowDef::Bool {
                    schema: "org.gnome.desktop.notifications",
                    key: "show-in-lock-screen",
                    title: "ロック画面にも出す",
                    subtitle: None,
                },
            ],
        }]),
    },
    PanelDef {
        id: "app-notifications",
        title: "アプリごとの通知",
        icon: "ringo-settings-notifications",
        content: PanelContent::Custom(CustomPageKind::AppNotifications),
    },
    PanelDef {
        id: "sound",
        title: "サウンド",
        icon: "ringo-settings-sound",
        content: PanelContent::Custom(CustomPageKind::Sound),
    },
    PanelDef {
        id: "lock-screen",
        title: "ロック画面",
        icon: "ringo-settings-privacy",
        content: PanelContent::Groups(&[
            GroupDef {
                title: "画面を消すまで",
                description: None,
                rows: &[RowDef::Int {
                    schema: "org.gnome.desktop.session",
                    key: "idle-delay",
                    title: "操作しないと画面を暗くする",
                    subtitle: Some("秒。0 で暗くしない"),
                    lo: 0.0,
                    hi: 3600.0,
                    step: 60.0,
                }],
            },
            GroupDef {
                title: "ロック",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.desktop.screensaver",
                        key: "lock-enabled",
                        title: "画面を暗くしたらロックする",
                        subtitle: None,
                    },
                    RowDef::Int {
                        schema: "org.gnome.desktop.screensaver",
                        key: "lock-delay",
                        title: "ロックするまで",
                        subtitle: Some("秒。画面が暗くなってから数える"),
                        lo: 0.0,
                        hi: 3600.0,
                        step: 30.0,
                    },
                ],
            },
        ]),
    },
    PanelDef {
        id: "privacy",
        title: "プライバシーとセキュリティ",
        icon: "ringo-settings-privacy",
        content: PanelContent::Groups(&[
            GroupDef {
                title: "デバイス",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.desktop.privacy",
                        key: "disable-camera",
                        title: "カメラを無効にする",
                        subtitle: None,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.privacy",
                        key: "disable-microphone",
                        title: "マイクを無効にする",
                        subtitle: None,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.system.location",
                        key: "enabled",
                        title: "位置情報を使う",
                        subtitle: Some("現在の構成では位置情報サービス (geoclue2) を無効化している"),
                    },
                ],
            },
            GroupDef {
                title: "履歴",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.desktop.privacy",
                        key: "remember-recent-files",
                        title: "最近使ったファイルを覚える",
                        subtitle: None,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.privacy",
                        key: "remove-old-trash-files",
                        title: "古いゴミ箱の中身を自動で消す",
                        subtitle: None,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.privacy",
                        key: "remove-old-temp-files",
                        title: "古い一時ファイルを自動で消す",
                        subtitle: None,
                    },
                    RowDef::Int {
                        schema: "org.gnome.desktop.privacy",
                        key: "old-files-age",
                        title: "自動で消すまでの日数",
                        subtitle: None,
                        lo: 1.0,
                        hi: 90.0,
                        step: 1.0,
                    },
                ],
            },
            GroupDef {
                title: "診断",
                description: None,
                rows: &[RowDef::Bool {
                    schema: "org.gnome.desktop.privacy",
                    key: "report-technical-problems",
                    title: "問題を自動で報告する",
                    subtitle: Some("Ringo 環境では自動クラッシュ送信サービスは動作していない"),
                }],
            },
        ]),
    },
    PanelDef {
        id: "keyboard",
        title: "キーボード",
        icon: "ringo-settings-keyboard",
        content: PanelContent::Custom(CustomPageKind::Keyboard),
    },
    PanelDef {
        id: "mouse",
        title: "マウス",
        icon: "ringo-settings-mouse",
        content: PanelContent::Groups(&[
            GroupDef {
                title: "ポインタ",
                description: Some("Ringo コンポジタ (libinput) へ即時反映されます"),
                rows: &[
                    RowDef::Range {
                        schema: "org.gnome.desktop.peripherals.mouse",
                        key: "speed",
                        title: "速さ",
                        subtitle: None,
                        lo: -1.0,
                        hi: 1.0,
                        step: 0.05,
                        digits: 2,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.mouse",
                        key: "natural-scroll",
                        title: "ナチュラルスクロール",
                        subtitle: Some("macOS と同じ向き"),
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.mouse",
                        key: "left-handed",
                        title: "左右のボタンを入れ替える",
                        subtitle: None,
                    },
                ],
            },
            GroupDef {
                title: "クリック",
                description: None,
                rows: &[
                    RowDef::Int {
                        schema: "org.gnome.desktop.peripherals.mouse",
                        key: "double-click",
                        title: "ダブルクリックの間隔",
                        subtitle: Some("ミリ秒"),
                        lo: 100.0,
                        hi: 1000.0,
                        step: 50.0,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.mouse",
                        key: "middle-click-emulation",
                        title: "左右同時押しで中クリック",
                        subtitle: None,
                    },
                ],
            },
        ]),
    },
    PanelDef {
        id: "display",
        title: "画面",
        icon: "ringo-settings-display",
        content: PanelContent::Custom(CustomPageKind::Displays),
    },
    PanelDef {
        id: "system",
        title: "システム",
        icon: "ringo-settings-system",
        content: PanelContent::Custom(CustomPageKind::System),
    },
    PanelDef {
        id: "software-update",
        title: "ソフトウェアアップデート",
        icon: "ringo-settings-software-update",
        content: PanelContent::Custom(CustomPageKind::SoftwareUpdate),
    },
    PanelDef {
        id: "trackpad",
        title: "トラックパッド",
        icon: "ringo-settings-mouse",
        content: PanelContent::Groups(&[
            GroupDef {
                title: "ポイントとクリック",
                description: Some("Ringo コンポジタ (libinput) へ即時反映されます"),
                rows: &[
                    RowDef::Range {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "speed",
                        title: "軌跡の速さ",
                        subtitle: None,
                        lo: -1.0,
                        hi: 1.0,
                        step: 0.05,
                        digits: 2,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "tap-to-click",
                        title: "タップでクリック",
                        subtitle: None,
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "tap-and-drag",
                        title: "タップしたまま動かしてドラッグ",
                        subtitle: None,
                    },
                    RowDef::Enum {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "click-method",
                        title: "副ボタンのクリック",
                        subtitle: Some("macOS は 2 本指でのクリック"),
                        choices: &[
                            StrChoice { value: "fingers", label: "2 本指でクリック" },
                            StrChoice { value: "areas", label: "右下の隅をクリック" },
                            StrChoice { value: "default", label: "既定に任せる" },
                            StrChoice { value: "none", label: "使わない" },
                        ],
                    },
                ],
            },
            GroupDef {
                title: "スクロールとズーム",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "natural-scroll",
                        title: "ナチュラルスクロール",
                        subtitle: Some("macOS と同じ向き"),
                    },
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "two-finger-scrolling-enabled",
                        title: "2 本指でスクロール",
                        subtitle: None,
                    },
                ],
            },
            GroupDef {
                title: "その他",
                description: None,
                rows: &[
                    RowDef::Bool {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "disable-while-typing",
                        title: "入力中は無効にする",
                        subtitle: None,
                    },
                    RowDef::Enum {
                        schema: "org.gnome.desktop.peripherals.touchpad",
                        key: "send-events",
                        title: "トラックパッドを使う",
                        subtitle: None,
                        choices: &[
                            StrChoice { value: "enabled", label: "常に使う" },
                            StrChoice { value: "disabled-on-external-mouse", label: "マウス接続中は使わない" },
                            StrChoice { value: "disabled", label: "使わない" },
                        ],
                    },
                ],
            },
        ]),
    },
    PanelDef {
        id: "power",
        title: "省エネルギー",
        icon: "ringo-settings-power",
        content: PanelContent::Custom(CustomPageKind::Power),
    },
];

pub fn find_panel(id: &str) -> Option<&'static PanelDef> {
    let resolved = match id {
        "menubar" | "notch" => "control-center",
        "update" | "updates" => "software-update",
        other => other,
    };
    PANELS.iter().find(|panel| panel.id == resolved)
}

#[derive(Deserialize, Serialize)]
struct SettingsState {
    last_panel: String,
}

fn state_path() -> PathBuf {
    glib::user_config_dir()
        .join("nixos-system-settings")
        .join("state.json")
}

pub fn load_last_panel() -> Option<String> {
    let raw = std::fs::read_to_string(state_path()).ok()?;
    let parsed: SettingsState = serde_json::from_str(&raw).ok()?;
    Some(parsed.last_panel)
}

pub fn save_last_panel(panel_id: &str) {
    let path = state_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&SettingsState {
        last_panel: panel_id.to_string(),
    }) {
        let _ = std::fs::write(path, json);
    }
}
