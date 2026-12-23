# Ringo

**Ringo** は、純 Rust 製 Wayland コンポジタ（`ringo-shell` / Smithay 0.7）＋ GTK4 layer-shell デスクトップ UI（`ringo-shell-ui`）＋純 Rust / GTK4・libadwaita 製自作アプリ群を備えた **NixOS ベースのデスクトップ環境 & OS ディストリビューション** です。

`gnome-shell`・`mutter`・`gjs`・`gnome-session`・`gnome-settings-daemon`・`nautilus`・`gnome-control-center`・`gnome-software` などの GNOME ランタイムに依存せず、純 systemd ユーザーセッション（`ringo-session`）で軽量に動作します。

> **Note**: このリポジトリは開発用リポジトリから Ringo デスクトップ環境・汎用 OS モジュール・独自アプリ群のみを自動抽出・サニタイズして同期している公開ミラーです。

---

## 主な特徴

- **純 Rust Wayland コンポジタ & デスクトップ UI (`desktop/ringo/shell/`)**
  - Smithay 0.7 ベースのコンポジタ `ringo-shell` と GTK4 layer-shell UI `ringo-shell-ui`
  - 透過 Dock（拡大・ドラッグ＆ドロップ並び替え）、Liquid Glass（ライト/ダーク・Matugen 動的アクセント連動）、メニューバー（20×20 Ringo エンブレム）、グローバルメニュー、ノッチ、Tile Assistant / タイリングウィンドウモード
  - ネイティブ `org.freedesktop.impl.portal.Background`（`ringo.portal`）とアプリ別通知制御
  - 省メモリ設計（GPU 壁紙共有キャッシュ、`app.slice` 分離、`systemd.oomd` + `earlyoom` 二段保護）
- **RAM 8 GB 既定プロファイル & 17 機能 Ringo SPモード (`modules/ringo-profile.nix`)**
  - 既定（`#ringo` / `#ringo-8gb`）は RAM 8 GB ノート PC 向けの省メモリ構成
  - 高性能機向けには「システム設定 → システム → SPモード」または `#ringo-sp` から Intel / AMD / NVIDIA GPU、複数ストレージ・RAID、仮想化（VFIO / VirGL）、ゲーム、ローカル LLM（Strata）、冷却・周辺機器、制作/開発アプリ群を宣言的に有効化可能
- **ハイブリッド UEFI / Legacy BIOS インストールメディア (`#installer-iso`)**
  - 16 GB USB メディア対応・日本語/英語対話型ターミナルインストーラー（`ringo-installer`）搭載
  - SPモード「無し」はオフライン完結で導入可能

---

## 独自アプリ・パッケージ群

### Ringo 統合デスクトップアプリ (`desktop/ringo/apps/`)

| パッケージ名 | 概要 |
|---|---|
| `ringo-shell-rs` | 純 Rust コンポジタ（`ringo-shell`）＆ GTK4 layer-shell UI（`ringo-shell-ui`） |
| `ringo-files-rs` | Files(RS) — GTK4/libadwaita 既定ファイルマネージャー（`files-rs.portal` / `FileManager1` / Quick Look / zstd・7z 展開） |
| `ringo-terminal-rs` | Ringo Terminal — Ghostty 互換の純 Rust 既定端末（GTK4/GSK 描画・Liquid Glass・アクセント連動） |
| `ringo-software-rs` | ソフトウェア — Flatpak AppStream / Flathub 対応の GTK4/libadwaita ソフトウェアストア |
| `spotlight-rs` | Ringo Spotlight — アプリ・ローカルファイル・音楽・計算・AI 質問ランチャー |
| `system-settings-rs` | システム設定 — 外観・ディスプレイ・ネットワーク・Bluetooth・キーボード・ノッチ・SPモード等を統合管理 |
| `system-manager-rs` | システム管理 — プロセス・リソース監視アプリ |
| `about-this-computer-rs` | このコンピュータについて |
| `ringo-calculator-rs` | 電卓（GTK4/libadwaita） |
| `ringo-text-editor-rs` | テキストエディター（GTK4/libadwaita） |
| `ringo-image-viewer-rs` | 画像ビューアー（GTK4/libadwaita） |
| `ringo-pdf-viewer-rs` | PDF ビューアー（GTK4/libadwaita + Poppler） |
| `cliamp-music-rs` / `cliamp-daemon-rs` | ミュージック GTK4 フロントエンド & ヘッドレス音楽再生デーモン |
| `airdrop-rs` | AirDrop（LocalSend / KDE Connect 統合） |
| `android-mirroring-rs` | Android ミラーリング GUI |
| `agent-memory-rs` / `agent-memory-manager-rs` | AI エージェント共有記憶 MCP サーバー・CLI・GUI マネージャー（[`docs/AGENT-MEMORY.md`](docs/AGENT-MEMORY.md)） |
| `google-calendar-rs` / `google-maps-rs` / `google-photos-rs` / `kindle-rs` / `youtube-desktop-rs` | Web アプリ Chromium ランチャー群 |

### スタンドアロン独自アプリ・OS ツール (`apps/`)

| パッケージ名 | 概要 |
|---|---|
| `ringo-installer-rs` | Ringo OS 対話型ターミナルインストーラー（純 Rust・外部クレート 0） |
| `x-viewer-rs` | X ビューアー（GTK4 + WebKitGTK 6.0、ライト/ダーク対応） |
| `elecom-mouse-rs` | ELECOM IST PLUS マウス設定 GUI/CLI |
| `steel-legend-rgb-rs` | ASRock B550M Steel Legend 照明制御 GUI/CLI |
| `cleanup-temp-rs` | 一時データ並列集計・削除 CLI（`cleanup-temp`） |
| `package-update-rs` | 独自パッケージ更新・検証エンジン（`package-update`） |
| `services-rs` / `kdeconnect-rs` | 各種トレイ・ファン制御・通信監視・VM 制御・非 Qt Rust KDE Connect デーモン |
| `steam-dual-gpu` / `googlebook-vm-rs` / `strata-rs` / `mcp-nixos-rs` | デュアル GPU Steam ラッパー、VM ホスト制御、Strata / OpenCode / NixOS MCP ツール群 |

---

## クイックスタート

### 1. 既存の NixOS Flake へ Ringo デスクトップ環境を導入する

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    ringo.url = "github:hatake716/ringo";
  };

  outputs = { nixpkgs, ringo, ... }: {
    nixosConfigurations.my-host = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        { nixpkgs.config.allowUnfree = true; }
        ./configuration.nix
        # Ringo デスクトップ環境のみを導入
        ringo.nixosModules.ringo
        # フル Ringo OS 基盤も含める場合は ringo.nixosModules.ringo-os を使用
      ];
    };
  };
}
```

### 2. Ringo OS インストールメディア (ISO) をビルドする

```bash
nix build github:hatake716/ringo#installer-iso
```

生成された `result/iso/*.iso` を USB メモリへ書き込んで起動すると、対話型インストーラーが自動で立ち上がります。

### 3. 独自アプリを個別にビルド・試用する

```bash
# 例: Ringo Terminal / Files(RS) / ソフトウェアストア / X ビューアー
nix build github:hatake716/ringo#ringo-terminal-rs
nix build github:hatake716/ringo#ringo-files-rs
nix build github:hatake716/ringo#ringo-software-rs
nix build github:hatake716/ringo#x-viewer-rs
```

### 4. Flake の検証

```bash
nix flake check --no-build --no-update-lock-file
```

---

## ディレクトリ構成

```text
.
├── flake.nix / flake.lock      # Flake 定義（nixosModules / overlays / packages / nixosConfigurations / checks）
├── configuration.nix           # Ringo OS エントリポイント
├── hardware-configuration.nix  # 汎用プレースホルダー（導入時に nixos-generate-config で置換）
├── desktop/ringo/              # Ringo デスクトップ環境本体（core / shell / extensions / apps / modules / ui / themes / wallpapers / docs）
├── apps/                       # インストーラー・周辺機器設定・X ビューアー・常駐サービス・OS ツール群
├── pkgs/                       # 独自パッケージレシピ・パッチ・検証チェック
├── modules/                    # Ringo OS 汎用 NixOS モジュール & SPモード定義
├── profiles/ringo-sp.nix       # Ringo SPモード有効化プロファイル
├── installer/iso.nix           # ハイブリッド UEFI / Legacy BIOS インストールメディア定義
├── home/ringo-user.nix         # 汎用ユーザー向け Home Manager 設定
├── lib/install-config.nix      # インストール設定 (ringo-install.json) ローダー
└── docs/                       # ドキュメント（AGENT-MEMORY.md、desktop/ringo/docs/*）
```
