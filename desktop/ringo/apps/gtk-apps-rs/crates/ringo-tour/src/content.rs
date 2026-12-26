//! Structured Japanese content, AI prompt examples, and manual maintenance guide
//! for Ringo Welcome Tour (`org.ringo.Tour`).

use crate::artwork::HeroScene;

pub struct FeatureCard {
    pub icon: &'static str,
    pub title: &'static str,
    pub body: &'static str,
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
}

pub const SLIDES: &[SlideHeader] = &[
    SlideHeader {
        step_label: "STEP 1 / 6 — Ringo OS の特徴",
        nav_short: "特徴",
        title: "ようこそ Ringo OS へ",
        lead: "純 Rust 製 Wayland コンポジタ・Liquid Glass UI・標準搭載 AI エージェント・宣言的 NixOS 基盤を組み合わせた、軽快で安全に成長させられるデスクトップ OS です。",
        scene: HeroScene::Welcome,
    },
    SlideHeader {
        step_label: "STEP 2 / 6 — デスクトップの使い方",
        nav_short: "基本操作",
        title: "Ringo デスクトップの基本操作",
        lead: "Spotlight・拡大 Dock・ノッチ・自動タイリング・統合システム設定など、毎日の操作を直感的に行える設計になっています。",
        scene: HeroScene::DesktopLayout,
    },
    SlideHeader {
        step_label: "STEP 3 / 6 — 初回起動時の推奨事項",
        nav_short: "初回更新",
        title: "最初にソフトウェアアップデートを一括実行しましょう",
        lead: "インストールメディア作成以降のセキュリティ修正・最新パッケージ・Flatpak ランタイムをまとめて反映するため、初回起動後に一括アップデートを行うことを強く推奨します。",
        scene: HeroScene::FirstBootUpdate,
    },
    SlideHeader {
        step_label: "STEP 4 / 6 — 日常の保守 & アプリ追加（推奨）",
        nav_short: "AI 保守",
        title: "日常の保守とアプリの追加は AI エージェントへ",
        lead: "Ringo は NixOS ベースの宣言的システムです。日常の保守作業やアプリの新規インストールは、標準搭載の AI エージェント（Claude Code・Codex・Antigravity）へ依頼することを強く推奨します。",
        scene: HeroScene::AiMaintenance,
    },
    SlideHeader {
        step_label: "STEP 5 / 6 — 手動保守ガイド（非推奨・上級者向け）",
        nav_short: "手動保守",
        title: "手動での保守・パッケージ管理方法（非推奨）",
        lead: "通常は AI エージェント経由での保守を推奨しますが、仕組みを理解したうえで手動管理したい方向けに、/etc/nixos の編集ルール・検証・反映・ロールバック手順を詳しくまとめています。",
        scene: HeroScene::ManualMaintenance,
    },
    SlideHeader {
        step_label: "STEP 6 / 6 — クイックスタート",
        nav_short: "はじめる",
        title: "準備は整いました！",
        lead: "まずはソフトウェアアップデートの一括実行から始めて、AI エージェントと一緒にこの PC だけの Ringo 環境を育てていきましょう。",
        scene: HeroScene::ReadyToStart,
    },
];

pub const RINGO_FEATURES: &[FeatureCard] = &[
    FeatureCard {
        icon: "preferences-desktop-theme-symbolic",
        title: "純 Rust コンポジタ & Liquid Glass UI",
        body: "GNOME ランタイムに依存しない独自の Wayland コンポジタ（ringo-shell）と GTK4 UI を採用。軽快な省メモリ動作とリアルタイムガラス透過・ノッチ・拡大 Dock・自動タイリングを両立します。",
    },
    FeatureCard {
        icon: "application-x-executable-symbolic",
        title: "内製の純 Rust / GTK4 標準アプリ群",
        body: "Files(RS)・Ringo Terminal・Spotlight・システム設定・システム管理・Ringo ソフトウェアストア・電卓・テキストエディター等を統一デザインで標準装備しています。",
    },
    FeatureCard {
        icon: "applications-science-symbolic",
        title: "AI エージェント & Chromium を初期搭載",
        body: "初期状態から Chromium・Codex・Claude Code・Antigravity（各 CLI およびデスクトップアプリ）を導入済み。ログイン直後から AI による開発や OS 管理を始められます。",
    },
    FeatureCard {
        icon: "security-high-symbolic",
        title: "NixOS 宣言的構成 & 安全ロールバック",
        body: "システム全体が /etc/nixos の設定ファイルで宣言的に管理されます。万一アップデート後に問題が起きても、ブートメニューや 1 コマンドで直前の正常な世代へ安全に戻せます。",
    },
];

pub const DESKTOP_USAGE_CARDS: &[FeatureCard] = &[
    FeatureCard {
        icon: "system-search-symbolic",
        title: "Spotlight（統合検索・AI 質問）",
        body: "Dock 左端のアイコンから起動。アプリの起動、ファイル検索、音楽再生、計算、システム設定へのジャンプ、AI エージェントへの質問を 1 つの検索バーで完結できます。",
    },
    FeatureCard {
        icon: "view-grid-symbolic",
        title: "Dock・ノッチ・自動タイリング",
        body: "初期 Dock には左から Spotlight・端末・システム設定・システム管理・Files(RS) を配置（ホバー拡大 2.5 倍・ドラッグ並び替え対応）。ウィンドウを重なりなく自動配置するタイリングモードも備えます。",
    },
    FeatureCard {
        icon: "preferences-desktop-appearance-symbolic",
        title: "外観・透明度・テーマのリアルタイム同期",
        body: "「システム設定 → 外観」でライト/ダーク・100 種のカラーテーマ・16bit ピクセルアートアイコン・全体の透明度（初期ライトモード・73%）を調整でき、「デスクトップと Dock」では Dock 拡大率や Dock 個別の透明度も調整できます。",
    },
    FeatureCard {
        icon: "preferences-system-symbolic",
        title: "Ringo SPモード（AI 拡張プロンプト集）",
        body: "GPU 最適化・増設ディスク/RAID・仮想化 (Docker / Windows 11 VM)・Steam・冷却制御などの拡張は「システム設定 → システム → Ringo SPモード」から専用プロンプトを AI へ渡すだけで構成できます。",
    },
];

pub const FIRST_BOOT_STEPS: &[FeatureCard] = &[
    FeatureCard {
        icon: "network-wireless-symbolic",
        title: "1. ネットワークへ接続する",
        body: "メニューバー右上のコントロールセンター、または「システム設定 → Wi-Fi / ネットワーク」からインターネットへ接続してください（有線 LAN は自動接続されます）。",
    },
    FeatureCard {
        icon: "software-update-available-symbolic",
        title: "2. システム設定 → ソフトウェアアップデートを開く",
        body: "下の「ソフトウェアアップデートを開く」ボタン、または Dock のシステム設定アイコンから「ソフトウェアアップデート」パネルを開きます。",
    },
    FeatureCard {
        icon: "emblem-ok-symbolic",
        title: "3. 「すべて一括アップデート」を実行する",
        body: "Flatpak アプリ・nixpkgs / Flake・Ringo 独自パッケージの更新とシステム再構築（nixos-rebuild switch）を、ライブ進捗を見ながらワンクリックで安全に一括完了できます。",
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
        badge: "アプリ追加",
        title: "新しいアプリケーションを Ringo へ安全にインストール",
        subtitle: "「〇〇」を入れたいアプリ名（例: Inkscape、Slack、Blender、VS Code）に書き換えて使います",
        prompt: r#"この PC の Ringo OS（/etc/nixos）に、アプリケーション「〇〇（ここにアプリ名を入力）」を新しくインストールしてください。

1. `/etc/nixos/AGENTS.md`（または `README.md`）、`modules/packages.nix`、`modules/flatpak.nix` を確認し、すでに導入済みでないか調べてください。
2. このアプリについて NixOS パッケージ（`modules/packages.nix`）と Flatpak（`modules/flatpak.nix`）のどちらで導入するのが最適か判断し、理由を説明して確認を取ってください。
3. 承認後、重複宣言を避けて該当ファイルへ宣言的に追記し、`nix flake check --no-build --no-update-lock-file /etc/nixos` と事前ビルドで成功を検証したうえで、最後に私が実行すべき `sudo nixos-rebuild switch` コマンドを案内してください。"#,
    },
    PromptExample {
        badge: "設定・トラブル解決",
        title: "不具合の調査や好みの設定カスタマイズを依頼",
        subtitle: "周辺機器・ネットワーク・アプリ動作などで困ったときの万能プロンプトです",
        prompt: r#"この PC の Ringo OS（/etc/nixos）で、次の困りごと（または希望するカスタマイズ）を調査して解決してください。

- 内容: （ここに症状ややりたいことを書いてください）

まず関連するログ・デバイス状態・`/etc/nixos` の該当モジュールを読み取り専用で確認し、原因と修正方針を説明してください。既存データや `stateVersion = "25.05"` を壊さない形で宣言的に修正し、ビルド検証を通してから `sudo nixos-rebuild switch` コマンドを案内してください。"#,
    },
];

pub const MANUAL_MAINTENANCE_CARDS: &[ManualCard] = &[
    ManualCard {
        title: "1. 設定ファイルの編集ルール（/etc/nixos の役割分担）",
        explanation: "Ringo では `nix-env -i` のような命令的な追加は使わず、すべて `/etc/nixos` 配下の宣言ファイルへ追記して管理します。\n\
• CLI ツール・Nix パッケージの追加 → `/etc/nixos/modules/packages.nix`（`environment.systemPackages`）\n\
• Flatpak GUI アプリの宣言的追加 → `/etc/nixos/modules/flatpak.nix`（`baseUserApps`）※ GUI なら「Ringo ソフトウェア」ストアからも導入できます\n\
• SP 拡張パラメータの宣言 → `/etc/nixos/sp-mode-overrides.json` / `modules/ringo-profile.nix`\n\
• 厳守事項: `system.stateVersion = \"25.05\"`・`home.stateVersion = \"25.05\"` は絶対に変更しないでください。新規ファイルを作成した場合は Nix Flake に認識させるため必ず `git -C /etc/nixos add -N <ファイル>` を実行します。",
        commands: r#"# 編集前に現在のファイル構成と変更状態を確認
git -C /etc/nixos status

# 新しい .nix ファイルを追加した場合（Flake 評価前に必須）
git -C /etc/nixos add -N /etc/nixos/<新規ファイルパス>"#,
    },
    ManualCard {
        title: "2. 手動での検証・ビルド・システム反映（アプリ追加・設定変更後）",
        explanation: "ファイルを編集したら、いきなり切り替えず「構文チェック → 事前ビルド → スイッチ」の 3 段階で反映します。\n\
※ 新規インストール機は `#ringo`（または SP 有効時 `#ringo-sp`）、Ringo 開発本機は `#nixos` を指定してください。",
        commands: r#"# ① Flake 構文・評価チェック（システム切り替えなし）
nix flake check --no-build --no-update-lock-file /etc/nixos

# ② 事前ビルド確認（新規導入機は #ringo、本機は #nixos）
nix build --no-link --no-update-lock-file \
  /etc/nixos#nixosConfigurations.ringo.config.system.build.toplevel

# ③ システムへ反映（問題なければ切り替え）
sudo nixos-rebuild switch --flake /etc/nixos#ringo --no-update-lock-file"#,
    },
    ManualCard {
        title: "3. 手動での日常保守（更新・不要世代の掃除・異常点検・ロールバック）",
        explanation: "パッケージの更新、古い世代とストアの清掃、systemd のエラー点検、および万一の障害時に直前の正常な状態へ戻すコマンドです。",
        commands: r#"# パッケージ定義の検証・Flake ロック更新・Flatpak 更新
/etc/nixos/update.sh packages validate
nix flake update --flake /etc/nixos
flatpak update -y

# 14 日より古い世代を削除し、Nix ストアの重複を最適化
sudo nix-collect-garbage --delete-older-than 14d
nix store optimise

# サービスの異常と起動時エラーログを確認
systemctl --failed ; systemctl --user --failed
journalctl -p err -b --no-pager

# 【緊急ロールバック】更新後に不具合が出たら直前の世代へ即座に復元
sudo nixos-rebuild switch --rollback"#,
    },
];
