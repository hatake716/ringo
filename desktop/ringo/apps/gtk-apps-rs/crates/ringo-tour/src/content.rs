//! Structured Japanese content, desktop usage guide, app installation guide,
//! AI prompt examples, and manual maintenance guide for Ringo Welcome Tour (`org.ringo.Tour`).

use crate::artwork::HeroScene;

pub struct FeatureCard {
    pub icon: &'static str,
    pub title: &'static str,
    pub body: &'static str,
}

pub struct ScreenshotSpec {
    pub filename: &'static str,
    pub tab_label: &'static str,
    pub title: &'static str,
    pub caption: &'static str,
}

pub struct ShortcutItem {
    pub keys: &'static str,
    pub action: &'static str,
}

pub struct PromptExample {
    pub badge: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub prompt: &'static str,
}

pub struct ManualCard {
    pub title: &'static str,
    pub explanation: &'static str,
    pub commands: &'static str,
}

pub struct SlideHeader {
    pub step_label: &'static str,
    pub nav_short: &'static str,
    pub title: &'static str,
    pub lead: &'static str,
    pub scene: HeroScene,
    pub screenshots: &'static [ScreenshotSpec],
}

pub const SLIDES: &[SlideHeader] = &[
    SlideHeader {
        step_label: "STEP 1 / 7 — Ringo OS の特徴",
        nav_short: "特徴",
        title: "ようこそ Ringo OS へ",
        lead: "GNOME ランタイムを使わず、純 Rust 製 Wayland コンポジタ・専用 Linux 7.4 カーネル・Liquid Glass UI・標準搭載 AI エージェント・宣言的 NixOS 基盤を組み合わせた、軽快で安全に成長させられるデスクトップ OS です。",
        scene: HeroScene::Welcome,
        screenshots: &[ScreenshotSpec {
            filename: "01-desktop-overview.png",
            tab_label: "初期デスクトップ",
            title: "Ringo デスクトップ全体（クリーンインストール直後）",
            caption: "ダークモード既定・Matugen 動的マルチカラー・デフォルトアプリアイコン＆Liquid Glass ウィジェット（16bit ピクセルアート切替対応）・Liquid Glass 61%・すりガラスノッチ（3 タブ・全モニター対応）・左端 28px 縦型ワークスペースバー（初期 2 段）・常時表示 5 項目 Dock・初期 5 ウィジェット（アプリランチャー含む）・20×20 Ringo エンブレム統一",
        }],
    },
    SlideHeader {
        step_label: "STEP 2 / 7 — デスクトップの操作方法",
        nav_short: "操作方法",
        title: "Ringo デスクトップの操作方法",
        lead: "Super 単押しの 2 次元全体ビュー・すりガラスノッチ・自動タイリング・検索対応ショートカット一覧（Super + K）で、キーボードでもマウスでも直感的に操作できます。",
        scene: HeroScene::DesktopLayout,
        screenshots: &[
            ScreenshotSpec {
                filename: "02-workspaces-overview.png",
                tab_label: "2D 全体ビュー",
                title: "2 次元仮想デスクトップ & 全体ビュー（Super 単押し）",
                caption: "Super 単押し（またはノッチ左端「全体ビュー」）で縦 2 段×列の 2D グリッドを表示（上部/左 28px バーと 20px 凹コーナーも一体化維持）。段/列の + 追加・D&D 移動・カード左上 × 安全削除・左端ホイール上下の段切替に対応します。",
            },
            ScreenshotSpec {
                filename: "03-notch-dashboard.png",
                tab_label: "ノッチ & OSD",
                title: "すりガラスノッチ & コントロールダッシュボード",
                caption: "ノッチを展開すると「全体ビュー」「アプリ」ボタンに加え、カレンダー（初期表示固定・天気統合）・コントロール（CPU/RAM/GPU ゲージ・トグル・スライダー・全トレイ集約）・通知（件数連動動的拡張）を統合表示します。",
            },
            ScreenshotSpec {
                filename: "04-terminal-and-files.png",
                tab_label: "タイリング & 端末",
                title: "自動タイリング・Ringo Terminal・Files(RS)",
                caption: "初期設定から自動タイリング（Super+L で切替）がオンで複数ウィンドウを自動分割。両アプリとも Liquid Glass 透明度（既定 61%）にライブ連動し、Ringo Terminal は Ctrl+Shift+B でディレクトリツリー、Files(RS) は F4 / Ctrl+` で下部統合端末を開けます。",
            },
            ScreenshotSpec {
                filename: "05-shortcuts-overlay.png",
                tab_label: "ショートカット",
                title: "検索対応キーボードショートカット一覧 (Super+K) & Bento ウィジェット",
                caption: "Super+K で全ショートカットを検索（システム設定で変更可）。初期配置の 5 つの Bento ウィジェット（世界時計・時計・カレンダー・天気・iPhone 風アプリランチャー）は全ディスプレイ同期＆グリッド自動整列／自由リサイズに対応します。",
            },
        ],
    },
    SlideHeader {
        step_label: "STEP 3 / 7 — アプリのインストール方法",
        nav_short: "アプリ導入",
        title: "アプリを宣言的にインストールする方法",
        lead: "Ringo OS は NixOS ベースの宣言的システムです。OS アップデートや世代切り替えをまたいでもアプリが消えたり壊れたりしない、3 つの公式手順を用意しています。",
        scene: HeroScene::InstallApps,
        screenshots: &[
            ScreenshotSpec {
                filename: "06-software-store.png",
                tab_label: "Ringo ソフトウェア",
                title: "Ringo ソフトウェア（macOS App Store 風の宣言的 Flatpak ストア）",
                caption: "初回「カタログを取得」で Flathub の 3,400 件以上を高速閲覧し、「入手」をクリックするだけで /etc/nixos/flatpak-apps.json へ自動宣言追記・事前ビルド・システム反映（失敗時自動ロールバック）まで完結します。",
            },
            ScreenshotSpec {
                filename: "07-spotlight.png",
                tab_label: "Spotlight",
                title: "Ringo Spotlight（Super + Space）",
                caption: "導入したアプリは即座に Spotlight のアプリ一覧・インクリメンタル検索から起動可能。ファイル検索・数式計算・設定パネルへのジャンプ・AI 質問もこの 1 画面から実行できます。",
            },
        ],
    },
    SlideHeader {
        step_label: "STEP 4 / 7 — 初回起動時の推奨事項",
        nav_short: "初回更新",
        title: "最初にソフトウェアアップデートを実行しましょう",
        lead: "インストールメディア作成以降のセキュリティ修正や最新改善を取り込むため、ネットワーク接続後に「ソフトウェアアップデート」から検証済み stable チャネルへ更新することを強く推奨します。",
        scene: HeroScene::FirstBootUpdate,
        screenshots: &[ScreenshotSpec {
            filename: "08-software-update.png",
            tab_label: "ソフトウェアアップデート",
            title: "システム設定 → ソフトウェアアップデート（ThinClient 構成）",
            caption: "検証済み github:hatake716/ringo/stable チャネルへの一括システム更新（重いローカルビルド防止ガード・署名付きキャッシュ事前ビルド・Flatpak 同時更新）とワンクリックロールバックを備えています。",
        }],
    },
    SlideHeader {
        step_label: "STEP 5 / 7 — 日常の保守 & Ringo SPモード",
        nav_short: "AI 保守",
        title: "日常の保守と環境拡張は AI エージェントへ",
        lead: "日常の健全性点検・トラブル解決・GPU/RAID/仮想化などの本格拡張（Ringo SPモード）は、標準搭載の AI エージェント（Claude Code・Codex・Antigravity）へ依頼するのが最も安全で確実です。",
        scene: HeroScene::AiMaintenance,
        screenshots: &[
            ScreenshotSpec {
                filename: "09-sp-mode.png",
                tab_label: "Ringo SPモード",
                title: "システム設定 → システム → Ringo SPモード（17 カテゴリ）",
                caption: "GPU 最適化（Intel / AMD / NVIDIA）・増設ディスク/MD RAID・Docker/KVM 仮想化・ローカル LLM・Steam・Sunshine・追加 34 アプリなど 17 カテゴリの専用プロンプトをワンクリックコピーして AI へ渡せます。",
            },
            ScreenshotSpec {
                filename: "10-system-manager.png",
                tab_label: "システム管理",
                title: "システム管理（グラフィカル htop・ファン・通信監視）",
                caption: "CPU コア別使用率・RAM/VRAM・グラフィカル htop プロセスモニター・Fan Studio・AI 利用枠・送受信パケット監視＆Cloudflare 速度測定を 1 つのアプリで確認・制御できます。",
            },
        ],
    },
    SlideHeader {
        step_label: "STEP 6 / 7 — 手動保守ガイド（上級者向け）",
        nav_short: "手動保守",
        title: "手動での保守・設定管理（上級者向け）",
        lead: "通常は GUI ストアや AI エージェント経由での保守を推奨しますが、手動で編集・復旧したい方向けに薄いホスト構成（/etc/nixos/flake.nix → stable）の保守コマンドをまとめています。",
        scene: HeroScene::ManualMaintenance,
        screenshots: &[],
    },
    SlideHeader {
        step_label: "STEP 7 / 7 — クイックスタート",
        nav_short: "はじめる",
        title: "準備は整いました！",
        lead: "まずは「ソフトウェアアップデート」から最新状態へ更新し、Ringo Spotlight や自作アプリ群、AI エージェントと一緒にこの PC だけの Ringo 環境を育てていきましょう。",
        scene: HeroScene::ReadyToStart,
        screenshots: &[ScreenshotSpec {
            filename: "11-apps-suite.png",
            tab_label: "標準アプリ群",
            title: "純 Rust + GTK4 / libadwaita 製の標準アプリ群",
            caption: "テキストエディター・関数モード搭載電卓・画像/PDF ビューアー・ミュージック・AI 共有記憶（Obsidian 風グラフビュー対応）・ファイル共有（LocalSend / KDE Connect）・Android ミラーリングを標準搭載しています。",
        }],
    },
];

pub const RINGO_FEATURES: &[FeatureCard] = &[
    FeatureCard {
        icon: "preferences-desktop-theme-symbolic",
        title: "純 Rust コンポジタ × Linux 7.4 カーネル v2",
        body: "GNOME 非依存の Smithay 0.7 Wayland コンポジタ（ringo-shell）と純 Rust BORE-RS スケジューラ＋ Ringo GPU-RS（Radeon RX 7000+ / GeForce RTX 3000+ Nova Rust 調停 / Intel Arc Xe 統一）搭載の専用 Linux 7.4 カーネル v2（linux-ringo）を採用。起動時約 1.1〜1.5 GiB・二段 OOM 保護（systemd.oomd + earlyoom）で軽快・安定して動作します。",
    },
    FeatureCard {
        icon: "preferences-desktop-appearance-symbolic",
        title: "洗練された初期 UI & 20×20 エンブレム統一",
        body: "初期設定からダークモード・Matugen 動的マルチカラー（100 テーマ選択可）・デフォルトアプリアイコン＆Liquid Glass ウィジェット（16bit ピクセルアート切替可）・Liquid Glass 61%・3 タブすりガラスノッチ・左端 28px ワークスペースバー（初期 2 段）・5 項目 Dock・アプリランチャー含む 5 ウィジェットが有効です。",
    },
    FeatureCard {
        icon: "application-x-executable-symbolic",
        title: "純 Rust 標準アプリ群 & AI エージェント標準搭載",
        body: "Files(RS)・Ringo Terminal・Spotlight・システム設定（最大 4 台モニター D&D 対応）・システム管理（グラフィカル htop）・Ringo ソフトウェア・AI 共有記憶（グラフビュー）に加え、Chromium・機能追加版 VSCodium（Ringo テーマ連携・日本語化・AI/Nix 拡張入り）・Codex・Claude Code・Antigravity・基本 Flatpak 9 種を初期装備。",
    },
    FeatureCard {
        icon: "security-high-symbolic",
        title: "純 Rust Nix (RNIX) × 検証済み stable チャネル",
        body: "導入先の /etc/nixos/flake.nix は github:hatake716/ringo/stable を参照する 10 行構成。純 Rust 製 Nix エンジン RNIX (2.28.0-rnix) と分離された設定ファイルにより、署名キャッシュ通過済みの安全な更新と即時ロールバックが可能です。",
    },
];

pub const DESKTOP_USAGE_CARDS: &[FeatureCard] = &[
    FeatureCard {
        icon: "view-grid-symbolic",
        title: "2 次元仮想デスクトップ & 全体ビュー",
        body: "Super 単押し（またはノッチ「全体ビュー」）で 2D グリッドを表示。段/列の追加や D&D 移動、カード左上 × での安全削除（ウィンドウ自動退避）に対応し、画面左端でのマウスホイール上下で段を直感的に切り替えられます。",
    },
    FeatureCard {
        icon: "view-more-symbolic",
        title: "3 タブノッチ・拡大 Dock・Bento ウィジェット",
        body: "ノッチ展開でカレンダー（天気統合・初期表示）・コントロール（CPU/RAM/GPU 計器・トグル・全トレイ集約）・通知にアクセス。下部 Dock は拡大率 2.5 倍、初期 5 つの Liquid Glass ウィジェット（よく使う順アプリランチャー含む）は全ディスプレイ同期＆グリッド自動整列が有効です。",
    },
    FeatureCard {
        icon: "window-new-symbolic",
        title: "自動タイリング・スナップ・スクラッチパッド",
        body: "自動タイリング（Super+L）は初期オンでウィンドウを自動分割し連動リサイズも対応。Super+Z でスナップレイアウト選択、Super+Alt+S / Super+S でスクラッチパッド出し入れ、Super+O で全スペースへピン留めできます。",
    },
    FeatureCard {
        icon: "utilities-terminal-symbolic",
        title: "Files(RS)・Ringo Terminal・外観/画面の即時同期",
        body: "Files(RS) は Ctrl+` / F4 で下部統合端末＆Space で Quick Look、Ringo Terminal は Ctrl+Shift+B でディレクトリツリーを展開。システム設定の「外観」「デスクトップと Dock」「画面（4 台 D&D）」がリアルタイム反映されます。",
    },
];

pub const DESKTOP_SHORTCUTS: &[ShortcutItem] = &[
    ShortcutItem { keys: "Super（単押し）", action: "2 次元仮想デスクトップ全体ビュー" },
    ShortcutItem { keys: "画面左端ホイール ↑↓", action: "仮想デスクトップの段（縦）切替" },
    ShortcutItem { keys: "Super + Space", action: "Ringo Spotlight（アプリ / ファイル / AI 質問）" },
    ShortcutItem { keys: "Super + K", action: "検索対応ショートカット一覧オーバーレイ" },
    ShortcutItem { keys: "Super + Return / Super + Shift + F", action: "Ringo Terminal / Files(RS) を開く" },
    ShortcutItem { keys: "Super + L / Super + Z", action: "自動タイリング切替 / スナップレイアウト" },
    ShortcutItem { keys: "Super + T / Super + F", action: "フローティング切替 / フルスクリーン Space" },
    ShortcutItem { keys: "Super + S / Super + Alt + S", action: "スクラッチパッド表示 / 出し入れ" },
    ShortcutItem { keys: "Super + 1〜0 / Super + Tab", action: "指定スペース / 前後のスペースへ移動" },
    ShortcutItem { keys: "Super + Shift + Ctrl + Space", action: "ライト / ダークモード即時切替" },
    ShortcutItem { keys: "Print / Shift + Print / Super + Ctrl + C", action: "全画面・範囲撮影 / 囲んで検索 (OCR)" },
    ShortcutItem { keys: "Super + W / Super + Ctrl + L", action: "ウィンドウを閉じる / 画面をロック" },
];

pub const INSTALL_APP_PROMPT: PromptExample = PromptExample {
    badge: "推奨：AI エージェントへ依頼",
    title: "新しいアプリケーションを Ringo へ宣言的にインストール",
    subtitle: "「〇〇」に入れたいアプリ名（例: VS Code, Inkscape, Obsidian, ripgrep）を書き換えてコピー＆送信します",
    prompt: r#"この PC の Ringo OS（/etc/nixos）に、アプリケーション「〇〇（ここにアプリ名を入力）」を新しくインストールしてください。

1. `/etc/nixos/flake.nix`・`/etc/nixos/local.nix`・`/etc/nixos/flatpak-apps.json` を確認し、すでに導入済みでないか調べてください。
2. このアプリについて NixOS パッケージ（`/etc/nixos/local.nix` の `environment.systemPackages`）と Flatpak（`/etc/nixos/flatpak-apps.json`）のどちらが最適か判断し、理由を説明して確認を取ってください。
3. 承認後、重複宣言を避けて該当ファイルへ宣言的に追記し、`nix flake check --no-build --no-update-lock-file /etc/nixos` と事前ビルドで成功を検証したうえで、最後に実行すべき `sudo nixos-rebuild switch` コマンドを案内してください。"#,
};

pub const MANUAL_INSTALL_CARD: ManualCard = ManualCard {
    title: "方法 3（手動・上級者向け）：/etc/nixos/local.nix または flatpak-apps.json を編集",
    explanation: "Nix パッケージは `/etc/nixos/local.nix` の `environment.systemPackages` へ、Flatpak アプリ（App ID）は `/etc/nixos/flatpak-apps.json` の `userApps` / `systemApps` 配列へ追記し、検証・事前ビルドを経て反映します（OS 更新後も設定はそのまま保持されます）。",
    commands: r#"# 1. Nix パッケージを /etc/nixos/local.nix へ追記する例:
#    environment.systemPackages = with pkgs; [ ripgrep fzf jq ];
# 2. Flatpak アプリを /etc/nixos/flatpak-apps.json の "userApps" へ追記する例:
#    "org.mozilla.firefox"

# 3. 構文チェック → 事前ビルド → 反映（SPモード有効時は #ringo-sp を指定）
nix flake check --no-build --no-update-lock-file /etc/nixos
nix build --no-link --no-update-lock-file \
  /etc/nixos#nixosConfigurations.ringo.config.system.build.toplevel
sudo nixos-rebuild switch --flake /etc/nixos#ringo --no-update-lock-file"#,
};

pub const FIRST_BOOT_STEPS: &[FeatureCard] = &[
    FeatureCard {
        icon: "network-wireless-symbolic",
        title: "1. ネットワークへ接続する",
        body: "画面上部のノッチ（コントロールタブ）、または「システム設定 → Wi-Fi / ネットワーク」からインターネットへ接続してください（有線 LAN は自動接続されます）。",
    },
    FeatureCard {
        icon: "software-update-available-symbolic",
        title: "2. システム設定 → ソフトウェアアップデートを開く",
        body: "下の「ソフトウェアアップデートを開く」ボタン、または Dock のシステム設定アイコンから「ソフトウェアアップデート」パネルを開きます。",
    },
    FeatureCard {
        icon: "emblem-ok-symbolic",
        title: "3. 「システムを更新」を実行する（検証済み stable チャネル）",
        body: "「システムアップデート（推奨）」横の「システムを更新」をクリックすると、重いビルド防止チェック・署名付きバイナリキャッシュ事前ビルド・Flatpak 同時更新をライブ進捗を見ながら安全に完了できます。",
    },
];

pub const AI_PROMPT_EXAMPLES: &[PromptExample] = &[
    PromptExample {
        badge: "日常の保守",
        title: "定期メンテナンス・健全性チェック・不要キャッシュ整理",
        subtitle: "月 1 回やディスク空き容量が気になったときにそのまま貼り付けて依頼できます",
        prompt: r#"この PC の Ringo OS（/etc/nixos）について、日常の保守メンテナンスを実施してください。

1. まず読み取り専用で現状を診断してください:
   - `systemctl --failed` および `systemctl --user --failed` で異常サービスがないか確認
   - `df -h /` でディスク空き容量と Nix ストア使用量を確認
   - `nix flake check --no-build --no-update-lock-file /etc/nixos` で設定の整合性を確認
2. 異常があれば原因と対処案をわかりやすく報告してください。
3. 古い NixOS 世代（14 日より前）の整理や不要キャッシュ削除の安全手順（`sudo nix-collect-garbage --delete-older-than 14d`、`cleanup-temp` 等）を提案し、私の確認を取ってから進めてください。"#,
    },
    PromptExample {
        badge: "設定・トラブル解決",
        title: "不具合の調査や好みの設定カスタマイズを依頼",
        subtitle: "周辺機器・ネットワーク・アプリ動作などで困ったときの万能プロンプトです",
        prompt: r#"この PC の Ringo OS（/etc/nixos）で、次の困りごと（または希望するカスタマイズ）を調査して解決してください。

- 内容: （ここに症状ややりたいことを書いてください）

まず関連するログ・デバイス状態・`/etc/nixos/local.nix` や関連設定を読み取り専用で確認し、原因と修正方針を説明してください。既存データや `stateVersion = "25.05"` を壊さない形で宣言的に修正し、ビルド検証を通してから `sudo nixos-rebuild switch` コマンドを案内してください。"#,
    },
    PromptExample {
        badge: "SPモード拡張",
        title: "この PC に最適な Ringo SPモード構成を診断・導入",
        subtitle: "GPU 最適化・Docker / Windows 11 VM・増設 RAID・ローカル LLM などを導入したいときに使います",
        prompt: r#"この PC の Ringo OS（/etc/nixos）について、実機のハードウェア構成（GPU・RAM・ストレージ）と用途に合わせて「Ringo SPモード」の最適な機能を診断・提案し、合意した項目を安全に有効化してください。

- やりたいこと: （例: Steam ゲーム、Docker / KVM 仮想化、増設 SSD マウント、開発アプリ一括導入）"#,
    },
];

pub const MANUAL_MAINTENANCE_CARDS: &[ManualCard] = &[
    ManualCard {
        title: "1. 薄いホスト構成（/etc/nixos）の役割分担と厳守事項",
        explanation: "Ringo OS は `nix-env -i` や素の `flatpak install` のような命令的変更を使わず、すべて `/etc/nixos` の宣言ファイルで管理します。\n\
• `/etc/nixos/flake.nix`: 上流 `github:hatake716/ringo/stable` を参照（OS 本体とロック済み `nixpkgs` を提供）\n\
• `/etc/nixos/local.nix`: ホスト固有の Nix パッケージ（`environment.systemPackages`）と NixOS 設定\n\
• `/etc/nixos/flatpak-apps.json`: Flatpak GUI アプリの宣言リスト（GUI ストア「Ringo ソフトウェア」からも自動更新）\n\
• `/etc/nixos/sp-mode-overrides.json`: Ringo SPモード 17 機能の有効化フラグ\n\
• 厳守事項: `system.stateVersion = \"25.05\"`・`home.stateVersion = \"25.05\"` は絶対に変更せず、新規 `.nix` ファイルを追加した場合は `git -C /etc/nixos add -N`（Git 管理時）を実行してください。",
        commands: r#"# 現在の /etc/nixos ファイル構成と適用状態を確認
ls -la /etc/nixos

# Git 管理している環境で新しい .nix ファイルを作成した場合（Flake 認識に必須）
git -C /etc/nixos add -N /etc/nixos/<新規ファイルパス>"#,
    },
    ManualCard {
        title: "2. 手動での検証・ビルド・システム反映（local.nix / flatpak-apps.json 編集後）",
        explanation: "設定ファイルを編集したら、いきなり切り替えず「構文チェック → 事前ビルド → スイッチ」の 3 段階で反映します。\n\
※ 標準構成は `#ringo`、SPモード有効化時は `#ringo-sp` を指定してください。",
        commands: r#"# ① Flake 構文・評価チェック（システム切り替えなし）
nix flake check --no-build --no-update-lock-file /etc/nixos

# ② 事前ビルド確認（SPモード有効時は #ringo-sp）
nix build --no-link --no-update-lock-file \
  /etc/nixos#nixosConfigurations.ringo.config.system.build.toplevel

# ③ システムへ反映（問題なければ切り替え）
sudo nixos-rebuild switch --flake /etc/nixos#ringo --no-update-lock-file"#,
    },
    ManualCard {
        title: "3. 手動での定期保守（チャネル更新・清掃・点検・緊急ロールバック）",
        explanation: "検証済み `stable` チャネルへの更新、古い世代と一時データの清掃、systemd の健全性点検、および不具合時の即時ロールバックコマンドです。",
        commands: r#"# 上流 Ringo (stable) チャネル更新 → 事前ビルド → 反映 & Flatpak 更新
sudo nix flake update ringo --flake /etc/nixos
nix build --no-link --no-update-lock-file \
  /etc/nixos#nixosConfigurations.ringo.config.system.build.toplevel
sudo nixos-rebuild switch --flake /etc/nixos#ringo --no-update-lock-file
flatpak update -y

# 14 日より古い世代を削除し、Nix ストア最適化と一時キャッシュ整理
sudo nix-collect-garbage --delete-older-than 14d
nix store optimise
cleanup-temp

# サービスの異常と起動時エラーログを確認
systemctl --failed ; systemctl --user --failed
journalctl -p err -b --no-pager

# 【緊急ロールバック】更新後に不具合が出たら直前の正常世代へ即座に復元
sudo nixos-rebuild switch --rollback"#,
    },
];
