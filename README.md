<div align="center">

<img src="docs/assets/ringo-mark.svg" alt="Ringo Emblem" width="136" height="136" />

# Ringo

**純 Rust 製 Wayland コンポジタ × Liquid Glass UI × 標準搭載 AI エージェント × 自作 GTK4 アプリ群を備えた NixOS ベースのデスクトップ環境 & OS ディストリビューション**

[![NixOS Flake](https://img.shields.io/badge/NixOS-Flake-5277C3?logo=nixos&logoColor=white)](flake.nix)
[![Rust](https://img.shields.io/badge/Compositor%20%26%20Apps-Pure%20Rust-000000?logo=rust&logoColor=white)](desktop/ringo/shell/ringo-shell-rs/)
[![Wayland](https://img.shields.io/badge/Display-Smithay%20Wayland-FFBC00?logo=wayland&logoColor=black)](desktop/ringo/shell/ringo-shell-rs/)
[![GTK4](https://img.shields.io/badge/UI-GTK4%20%2F%20libadwaita-4A86CF?logo=gtk&logoColor=white)](desktop/ringo/apps/gtk-apps-rs/)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)

</div>

---

<p align="center">
  <img src="docs/assets/screenshots/01-desktop-overview.png" alt="Ringo デスクトップ全体" width="100%" />
  <br />
  <sub>Ringo デスクトップ全体 — ダークモード既定・透明度 50%・Liquid Glass ノッチ（ぼかしオフ）・初期 5 項目 Dock（拡大率 2.5）・Bento ウィジェット・かじられていない 20×20 Ringo エンブレム</sub>
</p>

**Ringo** は、`gnome-shell`・`mutter`・`gjs`・`gnome-session`・`gnome-settings-daemon`・`nautilus`・`gnome-control-center`・`gnome-software` などの GNOME ランタイムを一切使わず、**純 systemd ユーザーセッション（`ringo-session`）＋ Smithay 0.7 ベースの純 Rust Wayland コンポジタ（`ringo-shell`）＋ GTK4 layer-shell デスクトップ UI（`ringo-shell-ui`）＋純 Rust / GTK4・libadwaita 製標準アプリ群**で構成されたデスクトップ環境および NixOS ディストリビューションです。

初期インストール直後から **Chromium・Codex・Claude Code・Antigravity（各 CLI およびデスクトップアプリ）** を標準搭載しており、初回起動ツアーガイドとプロンプト駆動の **Ringo SPモード** により、AI エージェントと対話しながらお使いの PC に合わせて安全に環境を成長させられます。

> **Note**: このリポジトリは開発用リポジトリから Ringo 環境・汎用 OS モジュール・独自アプリ群のみを自動抽出・サニタイズして一方向同期している公開リポジトリです。

---

## Ringo 環境の特徴と機能

### 1. 純 Rust Wayland コンポジタ & Liquid Glass デスクトップ

- **GNOME ランタイム完全脱依存**: `ringo-session` → `org.ringo.Shell@user.service` → `ringo-session.target` の純 systemd ユーザーセッションで、`ringo-shell`（Smithay 0.7）と `ringo-shell-ui`（GTK4 layer-shell）が直接起動します。
- **20×20 かじられていない Ringo エンブレム統一 & 5 色アクセント同期**: [`ringo-emblem-grid.txt`](desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt) を単一ソース（SSOT）として、メニューバー左上・`greetd` + `tuigreet` ログイン画面・Plymouth 起動画面・`fastfetch`・「このコンピュータについて」・ツアーガイド・ピクセルアート起動画面／対話型インストーラーまで統一適用し、5 色アクセントを自動同期します。
- **洗練された初期デスクトップ設定**: 新規インストール直後から **ダークモード**・**外観透明度 50%**・**Liquid Glass ノッチ（背景ぼかしオフ）**・**拡大率 2.5 のシンプル 5 項目 Dock**（Spotlight → ターミナル → システム設定 → システム管理 → Files(RS)）・**Wi-Fi 有効**・**トラックパッドのナチュラルスクロール有効**で即座に使い始められます。
- **省メモリ & 二段 OOM 保護**: GPU ごと単一共有の壁紙キャッシュ（`GpuWallpaperCache`）、GUI アプリの `app.slice` 分離、`systemd.oomd` + `earlyoom` の二段 OOM 保護、ネイティブ `org.freedesktop.impl.portal.Background`（`ringo.portal`）とアプリ別通知制御により、RAM 8 GB ノート PC でも軽快かつ安定して動作します。

---

### 2. 初回起動ツアーガイド & AI エージェント標準搭載

<p align="center">
  <img src="docs/assets/screenshots/09-welcome-tour.png" alt="Ringo ツアーガイド（初回起動ガイド）" width="100%" />
  <br />
  <sub>Ringo ツアーガイド (`ringo-tour-rs`) — 初回ログイン時に自動表示され、Ringo の特徴・初回一括アップデート・AI 保守プロンプト例・手動保守手順を案内</sub>
</p>

- **初回起動グラフィカルツアーガイド (`ringo-tour-rs`)**: インストール後の初回ログイン時に自動起動し、全 6 ステップで Ringo OS の特徴・基本操作・初回推奨アクション（ソフトウェアアップデートの一括実行）・AI エージェントを活用した日常保守／アプリ導入・手動保守手順をわかりやすく案内します。
- **AI エージェント & Chromium を初期搭載**: RAM 8 GB ノート PC 向けの標準構成（`#ringo` / `#ringo-8gb`）に、最初から **Chromium・Codex・Claude Code・Antigravity（各 CLI およびデスクトップアプリ）** を同梱しています。ツアーガイド内から具体的な保守・アプリ追加プロンプトをコピーし、各 AI エージェントや設定画面をワンクリックで起動できます。

---

### 3. 自動タイリング・Files(RS)・Ringo Terminal

<p align="center">
  <img src="docs/assets/screenshots/02-terminal-and-files.png" alt="Files(RS) と Ringo Terminal の自動タイリング表示" width="100%" />
  <br />
  <sub>自動タイリングで左右分割表示した Files(RS)（左）と純 Rust 既定端末 Ringo Terminal（右）</sub>
</p>

- **Tile Assistant & タイリングウィンドウモード**: ウィンドウ 1 枚なら自動最大化、複数枚なら重なりなく自動分割するタイリングモードと Snap Assist / 連動リサイズをコンポジタにネイティブ実装しています。
- **2 次元仮想デスクトップ & 全体ビュー**: `Super` キーのオーバービューから下方向へ仮想デスクトップの段を追加でき、左端の縦サムネイルと上部の横サムネイルが連動します（各段で右方向へ仮想デスクトップを追加可能）。`Super` 2 回連続押下または展開ノッチ左端の「全体ビュー」ボタンで全仮想デスクトップの 2 次元全体ビューを表示し、画面左端でのマウスホイール回転で縦方向に切り替えられます。
- **グラフィカル・ノッチダッシュボード**: 展開ノッチのヘッダーに「全体ビュー」と「アプリ」（メディア左隣・Spotlight アプリ欄を起動）を備え、コントロールタブに CPU / RAM / GPU のアークゲージ＋ライブスパークライン、Bento クイックトグル（Wi-Fi / Bluetooth / おやすみ / 夜間シフト）、音量・輝度スライダー、高コントラストなトレイインジケーターメニューを統合しています。
- **Files(RS) (`ringo-files-rs`)**: GTK4 + libadwaita 製の既定ファイルマネージャー。`files-rs.portal`（ファイル選択ポータル）と `org.freedesktop.FileManager1` D-Bus、`Space` キー Quick Look、zstd / 7z 圧縮・スマート展開、左ドラッグ矩形複数選択、クラウド連携、D&D、「端末で開く」に対応します。
- **Ringo Terminal (`ringo-terminal-rs`)**: Ghostty 互換の純 Rust 実装（4 クレート: `ringo-vt` / `ringo-pty` / `ringo-term-config` / `ringo-terminal-app`、Zig / libvte 非依存）。GTK4/GSK 描画、Liquid Glass、Ringo アクセントカラー自動同期、ルート〜CWD ディレクトリツリーサイドバー（`Ctrl+Shift+B`）、タブ・水平/垂直スプリット、fish / bash / zsh シェル統合（OSC 7 / 133）、Kitty グラフィックプロトコルに対応します。

---

### 4. Ringo ソフトウェア（App Store 風ソフトウェアストア）

<p align="center">
  <img src="docs/assets/screenshots/03-software-store.png" alt="Ringo ソフトウェアストア" width="100%" />
  <br />
  <sub>Ringo ソフトウェア — Flatpak AppStream / Flathub 対応の GTK4/libadwaita ソフトウェアストア</sub>
</p>

- `gnome-software` を完全置換する Rust + GTK4/libadwaita 製の既定ソフトウェアストア（`org.ringo.Software`）。
- Flatpak AppStream のローカル高速解析により起動直後から Flathub のアプリ一覧・カテゴリ別コレクション・ヒーローバナー・スクリーンショットカルーセルを表示し、インストール・起動・更新・削除をネイティブ UI で完結できます。

---

### 5. システム設定・外観カスタマイズ・ソフトウェアアップデート & プロンプト駆動 Ringo SPモード

<p align="center">
  <img src="docs/assets/screenshots/04-system-settings-appearance.png" alt="システム設定（外観・テーマパレット）" width="100%" />
  <br />
  <sub>システム設定「外観」 — ダーク既定・動的マルチカラー／手動 100 テーマ・16bit ピクセルアートアイコン切替・Liquid Glass 透明度 50%・デフォルト壁紙 9 枚</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/12-software-update.png" alt="システム設定（ソフトウェアアップデート）" width="100%" />
  <br />
  <sub>システム設定「ソフトウェアアップデート」 — 検証済み <code>stable</code> チャネル参照の薄いホスト構成・ステージング事前ビルド・Flatpak 更新・直前世代へのワンクリックロールバックに対応</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/10-system-settings-sp-mode.png" alt="システム設定（Ringo SPモード 一覧）" width="100%" />
  <br />
  <sub>システム設定「システム → Ringo SPモード」 — 標準搭載 AI エージェント起動導線と 17 カテゴリのワークステーション拡張メニュー</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/11-system-settings-sp-mode-prompt.png" alt="システム設定（Ringo SPモード AI 依頼プロンプト）" width="100%" />
  <br />
  <sub>Ringo SPモード詳細 — 項目をクリックすると実機調査から構成・検証まで指示済みの AI エージェント依頼プロンプトを表示し、ワンクリックでコピー可能</sub>
</p>

- **アプリ内完結の統合システム設定 (`system-settings-rs`)**: 全 22 パネル（Wi-Fi・Bluetooth・ネットワーク・通知・アプリごとの通知・サウンド・システム・**ソフトウェアアップデート**・外観・メニューバー／ノッチ・アクセシビリティ・デスクトップと Dock・画面・ロック画面・プライバシー・オンラインアカウント・キーボード・マウス・トラックパッド・プリンター・省エネルギー・アプリケーション）を 1 つの GTK4 アプリで統合管理します。
- **自在な外観とカラー同期**: 壁紙から自動抽出する Matugen 動的マルチカラー配色、固定アクセント、100 種類の人気カラーテーマ（Tokyo Night / Catppuccin / Kanagawa / Flexoki / Gruvbox / Oxocarbon 等）、アプリアイコンスタイル切替（デフォルト / アクセント連動 16bit ピクセルアート）、Liquid Glass 透明度・Dock 透明度＆拡大率調整、デフォルト壁紙 9 枚を備え、全自作 GTK4 アプリ・ノッチ・端末・ログイン画面までリアルタイム同期します。
- **プロンプト駆動の Ringo SPモード (`modules/ringo-profile.nix`)**:
  - GPU 最適化（Intel / AMD / NVIDIA・単体/デュアル）・高メモリビルド最適化・複数マウント & MD RAID (0/1/5/6/10)・GPU 連動 VM 加速（VFIO + Looking Glass / VirGL 3D）・Steam ゲーム環境・ローカル LLM（Strata）・分散レンダー（BlendFarm）・冷却/周辺機器・制作/開発追加アプリなどの全 17 カテゴリは、静的なオン/オフ切替ではなく、**各項目をクリックして表示される AI エージェント依頼プロンプト**を Codex / Claude Code / Antigravity へ渡すだけで、実機ハードウェア診断から宣言的構成・ビルド検証まで一貫して最適化できます。

---

### 6. Ringo Spotlight（統合検索・AI 質問ランチャー）

<p align="center">
  <img src="docs/assets/screenshots/05-spotlight.png" alt="Ringo Spotlight" width="100%" />
  <br />
  <sub>Ringo Spotlight — アプリ・ローカルファイル・音楽・アクション・設定・Web・AI 質問を単一 Liquid Glass オーバーレイで検索</sub>
</p>

- **Ringo Spotlight (`spotlight-rs` / `nix-spotlight`)**: ネイティブ高速ローカルファイル検索、アプリ起動履歴・利用頻度学習、音楽再生検索、電卓・システムアクション、各種設定へのダイレクトジャンプ、AI エージェントへの質問を Liquid Glass オーバーレイ 1 つで実行できます。

---

### 7. 標準 Rust/GTK4 アプリ群 & システム管理

<p align="center">
  <img src="docs/assets/screenshots/06-apps-suite.png" alt="Ringo テキストエディターと電卓" width="100%" />
  <br />
  <sub>純 Rust + GTK4/libadwaita 製の標準アプリ群（テキストエディター / 関数電卓）</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/07-system-manager.png" alt="システム管理（アクティビティモニター）" width="100%" />
  <br />
  <sub>システム管理 — CPU・メモリ・マルチ GPU・ローカル LLM・ストレージ監視、ファン曲線制御、AI 利用枠、通信セキュリティ・速度測定を統合</sub>
</p>

- **標準アプリをすべて純 Rust + GTK4/libadwaita で内製**: テキストエディター（マルチタブ・検索置換）、関数電卓、画像ビューアー、Poppler PDF ビューアー、このコンピュータについて、**初回起動ツアーガイド (`ringo-tour-rs`)**、ミュージック（GTK4 UI + ヘッドレス `cliamp-daemon-rs`）、ファイル共有（LocalSend / KDE Connect 統合）、Android ミラーリング、AI エージェント共有記憶マネージャー（[`docs/AGENT-MEMORY.md`](docs/AGENT-MEMORY.md)）。
- **システム管理 (`system-manager-rs`)**: マルチハードウェア移植対応の CPU・RAM・マルチ GPU（VRAM / 温度 / 使用率）・ローカル LLM（Strata）・ストレージリアルタイム監視に加え、汎用 hwmon ファン曲線制御（Fan Studio）・AI サービス利用枠表示・送受信パケット監視（詳細モーダル対応）・不審通信検知・Cloudflare HTTPS 通信速度測定を 1 つのアプリに統合しています。

---

### 8. ピクセルアート起動画面 & ハイブリッド UEFI / Legacy BIOS 対話型インストーラー

<p align="center">
  <img src="docs/assets/screenshots/13-installer-boot.png" alt="Ringo OS インストールメディア ピクセルアート GRUB 起動画面" width="100%" />
  <br />
  <sub>Ringo OS インストールメディア起動画面 — ピクセルアート Ringo エンブレム＆タイトルの専用 GRUB ブートメニュー</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/08-installer.png" alt="Ringo OS 対話型ターミナルインストーラー v1.4.0" width="100%" />
  <br />
  <sub>Ringo OS 対話型ターミナルインストーラー v1.4.0（Step 1〜7・ピクセルアートロゴ＆背景・外部クレート 0 の純 Rust 実装・約 5.5 GiB ハイブリッド ISO）</sub>
</p>

- **オフライン完結対応のハイブリッド ISO (`#installer-iso`、約 5.5 GiB / 16 GB USB 対応)**: 起動すると Ringo ピクセルアートデザインの GRUB ブートメニューを経て、`cage + foot`（DRM 非対応環境は Linux VT へ自動フォールバック）上で 20×20 Ringo エンブレム＆ピクセルフォント `Ringo` ロゴ付きの対話型インストーラー（`ringo-installer` v1.4.0）が立ち上がります。ライブ環境自体が Ringo 専用 Linux 7.4 カーネル（`linux-ringo`・純 Rust BORE-RS スケジューラ）で起動し、確認画面では Win11 x86-64-v3 CPU 互換性とカーネル構成を表示します。
- **7 ステップ質問・デュアルブート & 薄いホスト Flake (`ringo.lib.mkHost`)**: 言語・キーボード配列・タイムゾーン・地域・ユーザー/管理者設定・パスワード・インストール先ディスクの 7 ステップに答えるだけで、`github:hatake716/ringo/stable` を参照するクリーンな薄い `/etc/nixos/flake.nix` と個別設定ファイル群（`local.nix`・`flatpak-apps.json`・`sp-mode-overrides.json`・`ringo-install.json`）を **100% オフラインで導入完結**できます。OS アップデート時は検証済み `stable` チャネルと自動プルーニング付き署名済みバイナリキャッシュ（`hatake716/ringo@nix-cache`）からステージングで事前ビルドし、ビルド成功後にのみ `/etc/nixos/flake.lock` を原子的更新して `local.nix` 等の固有設定を保持したまま切り替えます。既存データがあるディスクでは **ディスク全消去** または **空きパーティション／未割り当て領域を選んでのデュアルブート導入（GRUB2 + `os-prober`・既存 ESP `/boot/efi` 共有）** を選択でき、初回ログイン後はツアーガイドと「システム設定 → システム → Ringo SPモード」から AI エージェントへ PC 最適化を依頼できます。

---

## 独自アプリ・パッケージ一覧

### Ringo 統合デスクトップアプリ (`desktop/ringo/apps/`)

| パッケージ名 | 概要 |
|---|---|
| `ringo-shell-rs` | 純 Rust コンポジタ（`ringo-shell` / Smithay 0.7）＆ GTK4 layer-shell UI（`ringo-shell-ui`） |
| `ringo-files-rs` | Files(RS) — GTK4/libadwaita 既定ファイルマネージャー（`files-rs.portal` / `FileManager1` / Quick Look / zstd・7z 展開） |
| `ringo-terminal-rs` | Ringo Terminal — Ghostty 互換の純 Rust 既定端末（GTK4/GSK 描画・Liquid Glass・アクセント連動） |
| `ringo-software-rs` | ソフトウェア — Flatpak AppStream / Flathub 対応の GTK4/libadwaita ソフトウェアストア |
| `ringo-tour-rs` | Ringo ツアーガイド — 初回起動時に自動表示されるグラフィカルな特徴・使い方・一括アップデート・AI 保守／手動保守ガイド |
| `spotlight-rs` | Ringo Spotlight — アプリ・ローカルファイル・音楽・計算・AI 質問ランチャー |
| `system-settings-rs` | システム設定 — 全 22 パネル（外観・ノッチ・Dock・ネットワーク・Bluetooth・ソフトウェアアップデート・プロンプト駆動 SPモード等）を統合管理 |
| `system-manager-rs` | システム管理 — マルチハードウェア対応のリソース監視・ファン曲線制御・AI 利用枠・通信セキュリティ＆速度測定統合アプリ |
| `about-this-computer-rs` | このコンピュータについて |
| `ringo-calculator-rs` | 電卓（GTK4/libadwaita・関数計算対応） |
| `ringo-text-editor-rs` | テキストエディター（GTK4/libadwaita・マルチタブ） |
| `ringo-image-viewer-rs` | 画像ビューアー（GTK4/libadwaita） |
| `ringo-pdf-viewer-rs` | PDF ビューアー（GTK4/libadwaita + Poppler） |
| `cliamp-music-rs` / `cliamp-daemon-rs` | ミュージック GTK4 フロントエンド & ヘッドレス音楽再生デーモン |
| `airdrop-rs` | ファイル共有（LocalSend / KDE Connect 統合） |
| `android-mirroring-rs` | Android ミラーリング GUI |
| `agent-memory-rs` / `agent-memory-manager-rs` | AI エージェント共有記憶 MCP サーバー・CLI・GUI マネージャー（[`docs/AGENT-MEMORY.md`](docs/AGENT-MEMORY.md)） |
| `google-calendar-rs` / `google-maps-rs` / `google-photos-rs` / `kindle-rs` / `youtube-desktop-rs` | Web アプリ専用 Chromium ランチャー群 |

### スタンドアロン独自アプリ・OS ツール (`apps/`・`pkgs/`)

| パッケージ名 | 概要 |
|---|---|
| `linux-ringo` | Ringo 専用 Linux 7.4 カーネル（Win11 x86-64-v3 限定・ゲーム/応答性特化・純 Rust BORE-RS スケジューラ・`/dev/ntsync`、`modules/boot.nix` と連携し独自パッケージ更新で自動追従） |
| `ringo-installer-rs` | Ringo OS 対話型ターミナルインストーラー v1.4.0（純 Rust・外部クレート 0・薄いホスト Flake 生成・デュアルブート・Win11 CPU 判定＆ピクセルアート対応） |
| `claude-desktop` | Claude デスクトップアプリ（Ringo 独自パッケージ自動更新対象） |
| `x-viewer-rs` | X ビューアー（GTK4 + WebKitGTK 6.0、ライト/ダーク両対応） |
| `elecom-mouse-rs` | ELECOM IST PLUS マウス設定 GUI/CLI |
| `steel-legend-rgb-rs` | ASRock B550M Steel Legend 照明制御 GUI/CLI |
| `cleanup-temp-rs` | 一時データ並列集計・削除 CLI（`cleanup-temp`） |
| `package-update-rs` | 独自パッケージ更新・検証エンジン（`package-update`） |
| `services-rs` / `kdeconnect-rs` | 各種トレイ・ファン制御・通信監視・VM 制御・非 Qt Rust KDE Connect デーモン |
| `steam-dual-gpu` / `googlebook-vm-rs` / `strata-rs` / `mcp-nixos-rs` | デュアル GPU Steam ラッパー、VM ホスト制御、Strata / OpenCode / NixOS MCP ツール群 |

---

## クイックスタート

### 1. Ringo ベースのホストを薄い Flake で管理する（推奨） / 既存 Flake へ導入する

#### 方法 A: 薄いホスト Flake（`ringo.lib.mkHost` × 検証済み `stable` チャネル・インストーラー標準）

```nix
{
  description = "Ringo OS Host Configuration";

  inputs.ringo.url = "github:hatake716/ringo/stable";

  outputs = { ringo, ... }:
    ringo.lib.mkHost {
      hostDir = ./.;
    };
}
```

`/etc/nixos/local.nix`（独自追加パッケージ・設定）・`sp-mode-overrides.json`・`flatpak-apps.json`・`ringo-install.json`・`hardware-configuration.nix` をホスト側に保持したまま、OS 本体・デスクトップ・独自パッケージ・ロック済み `nixpkgs` は検証済み `stable` チャネルから追従します。署名付きバイナリキャッシュ（`https://github.com/hatake716/ringo/releases/download/nix-cache`）はリリースゲート CI 通過時のみ `stable` へ昇格し、`cache-manifest.json` により旧世代アセットを自動整理します。

#### 方法 B: 既存の NixOS Flake へ Ringo モジュールのみを導入する

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    ringo.url = "github:hatake716/ringo/stable";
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

> **前提条件・推奨スペック**
> - 対象アーキテクチャ / CPU: **x86_64 (`x86-64-v3`、Windows 11 対応 Intel 第 8 世代以降 / AMD Zen+・Zen 2 以降)**（専用 Linux 7.4 `linux-ringo` カーネル要件）
> - 空きストレージ: **40〜50 GB 以上**（ビルド中間キャッシュ + 出力 ISO 約 5.5 GiB）
> - メモリ: **8 GB 以上（16 GB 推奨）**（Rust 製コンポジタ・GTK4 アプリ群をソースからビルドするため）
> - 書き込み用 USB メモリ: **16 GB 以上**
>
> Ringo OS の ISO 定義は NixOS Flake ですが、NixOS 以外の OS（Windows / Debian・Ubuntu / Arch Linux）でも **Docker コンテナ（`nixos/nix`）** または **各 OS の Nix パッケージマネージャー / WSL2** を使って同じ ISO をそのままビルドできます。ホスト環境へ Nix を直接入れたくない場合は **Docker 方式** を推奨します。

#### NixOS の場合

```bash
nix build github:hatake716/ringo#installer-iso
```

出力先: `result/iso/ringo-installer-*.iso`

#### Windows の場合（Docker Desktop / WSL2）

- **方法 A: Docker Desktop（ホスト・WSL2 へ Nix を個別導入せずビルド）**

  [Docker Desktop for Windows](https://www.docker.com/products/docker-desktop/)（WSL2 バックエンド有効）を起動し、PowerShell で実行します。

  ```powershell
  mkdir -Force .\out
  docker run --rm `
    -v ringo-nix-store:/nix `
    -v "${PWD}/out:/out" `
    nixos/nix:latest `
    sh -euxc 'nix --extra-experimental-features "nix-command flakes" --option sandbox false --option filter-syscalls false build github:hatake716/ringo#installer-iso --out-link /tmp/ringo-iso && cp -L /tmp/ringo-iso/iso/*.iso /out/ && chmod 0644 /out/*.iso'
  ```

  出力先: `.\out\ringo-installer-*.iso`（ビルド後にキャッシュ用ボリュームを削除する場合: `docker volume rm ringo-nix-store`）

- **方法 B: WSL2（Ubuntu）+ Nix パッケージマネージャー**

  1. PowerShell（管理者）で WSL2 に Ubuntu を導入します（メモリ不足を防ぐため、必要に応じて `%USERPROFILE%\.wslconfig` に `memory=12GB` / `swap=8GB` 等を設定してください）。

     ```powershell
     wsl --install -d Ubuntu
     ```

  2. Ubuntu (WSL2) ターミナルで Nix を導入します（`systemd` が無効な WSL2 環境では `--daemon` の代わりに `--no-daemon` を指定）。

     ```bash
     sudo apt update && sudo apt install -y curl xz-utils
     sh <(curl --proto '=https' --tlsv1.2 -L https://nixos.org/nix/install) --daemon
     ```

  3. Ubuntu (WSL2) ターミナルを開き直し、ISO をビルドして Windows 側へコピーします。

     ```bash
     nix --extra-experimental-features "nix-command flakes" \
       build github:hatake716/ringo#installer-iso

     # Windows のダウンロードフォルダへコピー（<Windowsユーザー名> を置換）
     cp -L result/iso/*.iso "/mnt/c/Users/<Windowsユーザー名>/Downloads/"
     ```

#### Debian / Ubuntu の場合

- **方法 A: Docker コンテナでビルド（ホストに Nix を入れない・推奨）**

  ```bash
  sudo apt update && sudo apt install -y docker.io
  sudo systemctl enable --now docker

  mkdir -p ./out
  sudo docker run --rm \
    -v ringo-nix-store:/nix \
    -v "$PWD/out:/out" \
    nixos/nix:latest \
    sh -euxc '
      nix --extra-experimental-features "nix-command flakes" \
        --option sandbox false \
        --option filter-syscalls false \
        build github:hatake716/ringo#installer-iso \
        --out-link /tmp/ringo-iso
      cp -L /tmp/ringo-iso/iso/*.iso /out/
      chmod 0644 /out/*.iso
    '
  ```

  出力先: `./out/ringo-installer-*.iso`（キャッシュ削除: `sudo docker volume rm ringo-nix-store`。`podman` でも同等の引数で実行できます）

- **方法 B: Nix パッケージマネージャーを直接導入してビルド**

  ```bash
  sudo apt update && sudo apt install -y curl xz-utils
  sh <(curl --proto '=https' --tlsv1.2 -L https://nixos.org/nix/install) --daemon
  ```

  シェルを開き直したあと、以下を実行します（出力先: `result/iso/ringo-installer-*.iso`）。

  ```bash
  nix --extra-experimental-features "nix-command flakes" \
    build github:hatake716/ringo#installer-iso
  ```

#### Arch Linux の場合

- **方法 A: Docker コンテナでビルド（ホストに Nix を入れない）**

  ```bash
  sudo pacman -S --needed docker
  sudo systemctl enable --now docker

  mkdir -p ./out
  sudo docker run --rm \
    -v ringo-nix-store:/nix \
    -v "$PWD/out:/out" \
    nixos/nix:latest \
    sh -euxc '
      nix --extra-experimental-features "nix-command flakes" \
        --option sandbox false \
        --option filter-syscalls false \
        build github:hatake716/ringo#installer-iso \
        --out-link /tmp/ringo-iso
      cp -L /tmp/ringo-iso/iso/*.iso /out/
      chmod 0644 /out/*.iso
    '
  ```

  出力先: `./out/ringo-installer-*.iso`（キャッシュ削除: `sudo docker volume rm ringo-nix-store`）

- **方法 B: `pacman` から公式 `nix` パッケージを導入してビルド**

  ```bash
  sudo pacman -S --needed nix
  sudo usermod -aG nix-users "$USER"
  sudo systemctl enable --now nix-daemon.socket
  ```

  グループ反映のため一度ログインし直したあと（必要に応じて `source /etc/profile.d/nix-daemon.sh` を実行）、以下でビルドします（出力先: `result/iso/ringo-installer-*.iso`）。

  ```bash
  nix --extra-experimental-features "nix-command flakes" \
    build github:hatake716/ringo#installer-iso
  ```

  > **Tip**: Arch Linux は既定で `/tmp` が RAM 上の `tmpfs` のため、メモリ容量が少ない環境では `sudo systemctl edit nix-daemon.service` で `[Service]` に `Environment="TMPDIR=/var/tmp"` を追記し、`sudo systemctl restart nix-daemon.service` してからビルドすると `/tmp` 容量不足を防げます。

#### 生成された ISO を USB メモリへ書き込む

- **Linux（NixOS / Debian / Ubuntu / Arch 共通）**

  ```bash
  # 接続した 16 GB 以上の USB メモリのデバイス名（例: /dev/sdX）を確認
  lsblk -d -o NAME,SIZE,MODEL,TRAN,RM

  # ISO を書き込み（/dev/sdX は必ず確認した USB デバイスへ置換）
  sudo dd if=result/iso/ringo-installer-*.iso of=/dev/sdX bs=4M status=progress oflag=sync
  # ※ Docker 方式で出力した場合は if=./out/ringo-installer-*.iso を指定
  ```

- **Windows**
  - [Rufus](https://rufus.ie/)（書き込み方式の確認画面では **「DD イメージモードで書き込む」** を選択）または [balenaEtcher](https://etcher.balena.io/) で 16 GB 以上の USB メモリへ書き込みます。

書き込んだ USB メモリから PC を起動すると、ピクセルアート起動画面から対話型インストーラーが自動で立ち上がります。

### 3. 独自アプリを個別にビルド・試用する

```bash
# 例: Ringo Terminal / Files(RS) / ソフトウェアストア / ツアーガイド / X ビューアー
nix build github:hatake716/ringo#ringo-terminal-rs
nix build github:hatake716/ringo#ringo-files-rs
nix build github:hatake716/ringo#ringo-software-rs
nix build github:hatake716/ringo#ringo-tour-rs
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
├── flake.nix / flake.lock      # Flake 定義（lib.mkHost / nixosModules / overlays / packages / legacyPackages.cacheExtras / checks）
├── configuration.nix           # Ringo OS エントリポイント
├── lib/
│   ├── mk-host.nix             # 薄いホスト & ISO 参照構成ビルダー（ringo.lib.mkHost / mkInstalledRef）
│   └── install-config.nix      # インストール設定 (ringo-install.json) ローダー
├── desktop/ringo/              # Ringo デスクトップ環境本体（core / shell / extensions / apps / modules / ui / themes / wallpapers / docs）
├── apps/                       # インストーラー・周辺機器設定・X ビューアー・常駐サービス・OS ツール群
├── pkgs/                       # 独自パッケージレシピ・パッチ・検証チェック
├── modules/                    # Ringo OS 汎用 NixOS モジュール & SPモード定義
├── profiles/ringo-sp.nix       # Ringo SPモード有効化プロファイル
├── installer/iso.nix           # ハイブリッド UEFI / Legacy BIOS インストールメディア定義
├── home/ringo-user.nix         # 汎用ユーザー向け Home Manager 設定
├── tests/                      # インストーラー・ホスト互換フィクスチャ・単体テスト
└── docs/                       # ドキュメント・Ringo マーク・スクリーンショット（docs/assets/*, AGENT-MEMORY.md）
```

---

## ライセンス

Copyright © 2026 hatake716

このリポジトリ全体および結合配布物は **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** のもとで公開されています。全文は [`LICENSE`](LICENSE) を参照してください。

各コンポーネントはそれぞれの `Cargo.toml` / 同梱ライセンスファイルに記載のライセンス（いずれも `GPL-3.0-or-later` 互換）に従います。

| ライセンス | 主な対象コンポーネント |
|---|---|
| **GPL-3.0-or-later** | `ringo-shell-rs`（コンポジタ・UI・IPC）、`ringo-liquid-glass-rs`、`ringo-menu-bar-rs`、`ringo-global-menu-rs` |
| **GPL-2.0-or-later** | `ringo-dock-rs`、`apps/steel-legend-rgb`（[`COPYING`](apps/steel-legend-rgb/COPYING)） |
| **MIT** ([`LICENSES/MIT.txt`](LICENSES/MIT.txt)) | `ringo-common`、`ringo-tools-rs`、`ringo-notch-rs`、`ringo-files-rs`、`ringo-terminal-rs`、`gtk-apps-rs`（`system-settings`・`system-manager`・`ringo-software`・`ringo-tour` 等）、`spotlight-rs`、`music-rs`、`web-launchers-rs`、`ringo-installer-rs`、`x-viewer-rs`、`elecom-mouse`、`services-rs`、`cleanup-temp-rs`、`package-update-rs`、`steam-dual-gpu-rs`、`strata-rs` 等 |

※ `pkgs/` 配下の外部パッケージレシピ・パッチおよびサードパーティ製資産・壁紙・テーマは、各アップストリームのライセンスに従います。
