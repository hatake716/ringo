<div align="center">

<img src="docs/assets/ringo-mark.svg" alt="Ringo Emblem" width="136" height="136" />

# Ringo

**純 Rust 製 Wayland コンポジタ × 純 Rust 製 Nix ビルドシステム (`RNIX`) × 専用 Linux 7.4 カーネル v4-gpucc (`linux-ringo`) × Liquid Glass UI × 標準搭載 AI エージェント × 自作 GTK4 アプリ群を備えた NixOS ベースのデスクトップ環境 & OS ディストリビューション**

[![Installer ISO](https://img.shields.io/badge/Installer%20ISO-v1.5.7%20(%3C1.5%20GB)-0A84FF?logo=nixos&logoColor=white)](https://github.com/hatake716/ringo/releases/tag/installer-iso)
[![NixOS Flake](https://img.shields.io/badge/NixOS-Flake-5277C3?logo=nixos&logoColor=white)](flake.nix)
[![RNIX](https://img.shields.io/badge/Nix%20Engine-RNIX%20(Pure%20Rust)-CE422B?logo=rust&logoColor=white)](pkgs/rnix.nix)
[![Rust](https://img.shields.io/badge/Compositor%20%26%20Apps-Pure%20Rust-000000?logo=rust&logoColor=white)](desktop/ringo/shell/ringo-shell-rs/)
[![Wayland](https://img.shields.io/badge/Display-Smithay%20Wayland%20144Hz-FFBC00?logo=wayland&logoColor=black)](desktop/ringo/shell/ringo-shell-rs/)
[![Kernel](https://img.shields.io/badge/Kernel-Linux%207.4%20v4--gpucc%20Pure%20C%20BORE%20%2B%20GPU-2F855A?logo=linux&logoColor=white)](pkgs/linux-ringo.nix)
[![GTK4](https://img.shields.io/badge/UI-GTK4%20%2F%20libadwaita-4A86CF?logo=gtk&logoColor=white)](desktop/ringo/apps/gtk-apps-rs/)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)

</div>

> [!CAUTION]
> **【重要】現在開発版のため、インストールおよびインストール後の不具合はすべて自己責任でご利用ください**
>
> Ringo OS は現在 **開発版（Development Build）** として公開しています。仕様の変更や予期せぬ不具合・システム不整合・起動不能・データ損失・ハードウェア／周辺機器の動作不良などが発生する可能性があります。
> **配布 ISO イメージや Flake からのインストール作業、およびインストール後に生じたあらゆる不具合・損害については、すべて利用者ご自身の責任（自己責任）において行ってください。**
> 実機へ導入する前には必ず大切なデータのバックアップを取得し、可能であれば仮想マシン（QEMU/KVM 等）または検証用 PC で十分にお確かめのうえご利用ください。

---

<p align="center">
  <strong>Ringo OS の特徴まとめスライド（4 枚・クリックで拡大）</strong>
</p>

<table>
  <tr>
    <td width="50%" align="center">
      <a href="docs/assets/slides/ringo-slide-01-overview.png">
        <img src="docs/assets/slides/ringo-slide-01-overview.png" alt="Slide 01: Ringo OS 概要・アイデンティティ" width="100%" />
      </a>
      <br />
      <sub><b>01. 概要・アイデンティティ</b> — 純 Rust × ダーク 61% Liquid Glass × デフォルト UI (16bit 切替可)</sub>
    </td>
    <td width="50%" align="center">
      <a href="docs/assets/slides/ringo-slide-02-architecture.png">
        <img src="docs/assets/slides/ringo-slide-02-architecture.png" alt="Slide 02: 純 Rust 4 層コアアーキテクチャ" width="100%" />
      </a>
      <br />
      <sub><b>02. 4 層コアアーキテクチャ</b> — Smithay 0.7 (144Hz / 純 GPU) / RNIX / linux-ringo 7.4 v4-gpucc (純 C)</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <a href="docs/assets/slides/ringo-slide-03-desktop-apps.png">
        <img src="docs/assets/slides/ringo-slide-03-desktop-apps.png" alt="Slide 03: デスクトップ体験 & 純 Rust 標準アプリ" width="100%" />
      </a>
      <br />
      <sub><b>03. デスクトップ体験 &amp; 独自アプリ</b> — 2D 空間 / ノッチ / 13 種ウィジェット / Files(RS) / 端末</sub>
    </td>
    <td width="50%" align="center">
      <a href="docs/assets/slides/ringo-slide-04-ai-declarative.png">
        <img src="docs/assets/slides/ringo-slide-04-ai-declarative.png" alt="Slide 04: AI 標準搭載・SP モード & 宣言的運用" width="100%" />
      </a>
      <br />
      <sub><b>04. AI 連携 &amp; 宣言的運用</b> — SP モード 17 項目 / AI 共有記憶 (GitHub 同期) / &lt;1.5GB ISO v1.5.1</sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/assets/screenshots/01-desktop-overview.png" alt="Ringo デスクトップ全体（最新インストーラー v1.5.1 新規導入直後）" width="100%" />
  <br />
  <sub>最新ネットインストール ISO（Ringo 27.05 / v1.5.1）から新規インストールした直後の Ringo デスクトップ — ダークモード既定・Matugen 動的マルチカラー・デフォルトアプリアイコン &amp; Liquid Glass ウィジェット（16bit ピクセルアート切替対応）・Liquid Glass 透明度 61%（<code>0.61</code>）・すりガラスノッチ（カレンダー〔東京 初期地域・天気連動〕／コントロール／通知、ぼかしオン <code>22</code> / <code>44</code>・全モニター表示・初期通知ゼロ）・左端 28px 縦型バー（ワークスペース段切替＆アプリスイッチャー・凹コーナー＆初期 2 段構成）・常時表示の拡大率 2.5 初期 5 項目 Dock・自動タイリング既定オン・初期 5 ウィジェット（世界時計・時計・カレンダー・天気・<code>A-Z・あ</code> 自動並び替え対応アプリランチャー）・厳選デフォルト壁紙 10 枚・20×20 Ringo エンブレム</sub>
</p>

**Ringo** は、`gnome-shell`・`mutter`・`gjs`・`gnome-session`・`gnome-settings-daemon`・`nautilus`・`gnome-control-center`・`gnome-software` などの GNOME ランタイムを一切使わず、**純 systemd ユーザーセッション（`ringo-session`）＋ Smithay 0.7 ベースの純 Rust Wayland コンポジタ（`ringo-shell`、144Hz DRM VBlank ペーシング対応）＋ 純 GPU GSK 描画の GTK4 layer-shell デスクトップ UI（`ringo-shell-ui`）＋ Snix ベースの純 Rust Nix/NixOS ビルドシステム（`RNIX`）＋ Ringo 専用 Linux 7.4 カーネル v4-gpucc（`linux-ringo`）＋ 純 Rust / GTK4・libadwaita 製独自アプリ群**で構成されたデスクトップ環境および NixOS ディストリビューションです。

[GitHub Releases](https://github.com/hatake716/ringo/releases/tag/installer-iso) から直接ダウンロードできる軽量ネットインストール ISO（**v1.5.7・約 703 MiB / 1.5 GB 未満**・SHA-256: `862e72b12e4440c10efda74788e910fbbb7f7914c25e7355568f3ba53aee681d`）から導入でき、導入直後から **Chromium・機能追加版 VSCodium（Ringo テーマ連携・日本語化・Nix IDE / JetBrains Product Icon Theme / Claude Code / Codex / Google Antigravity 拡張入り）・Codex・Claude Code・Antigravity（各 CLI およびデスクトップアプリ）・Chromium ベース Web アプリ 5 種（YouTube Desktop / Google カレンダー / Google マップ / Google フォト / Kindle）＋基本 Flatpak 9 種（Google Chrome・LibreOffice・Adobe Reader・Obsidian 等）** を標準搭載しています。初回起動ツアーガイド・検証済み `stable` チャネルによる安全なソフトウェアアップデート・プロンプト駆動の **Ringo SPモード** によって、AI エージェントと対話しながらお使いの PC に合わせて環境を育てられます。

> **Note**: このリポジトリは開発用リポジトリから Ringo 環境・汎用 OS モジュール・独自アプリ群のみを自動抽出・サニタイズして一方向同期している公開リポジトリです。本ページのスクリーンショット（全 21 枚）はすべて、最新ネットインストール ISO（v1.5.1）から仮想マシン（UEFI / OVMF）へクリーンインストールした実環境で撮影しています。

## 目次

- [最新仕様による Ringo OS の主な特徴](#最新仕様による-ringo-os-の主な特徴)
- [インストール方法（ISO イメージからのインストール / Flake 導入）](#インストール方法iso-イメージからのインストール--flake-導入)
- [Ringo 独自のデスクトップ操作ガイド](#ringo-独自のデスクトップ操作ガイド)
- [Ringo 独自アプリの特徴](#ringo-独自アプリの特徴)
- [アプリの新規インストール方法](#アプリの新規インストール方法)
- [ソフトウェアアップデートによる保守作業のやり方](#ソフトウェアアップデートによる保守作業のやり方)
- [ディレクトリ構成・ライセンス](#ディレクトリ構成)

---

## 最新仕様による Ringo OS の主な特徴

### 1. 純 Rust Wayland コンポジタ × 純 Rust Nix (`RNIX`) × 専用 Linux 7.4 カーネル v4-gpucc (`linux-ringo`) × 超省メモリ設計

- **GNOME ランタイム完全脱依存・144Hz VBlank & 純 GPU 描画**: `ringo-session` → `org.ringo.Shell@user.service` → `ringo-session.target` の純 systemd ユーザーセッションで、`ringo-shell`（Smithay 0.7）と `ringo-shell-ui`（GTK4 layer-shell）が直接起動します。`ringo-shell` は DRM ページフリップ／VBlank 完了に同期した **144Hz フレームペーシング**と不可視ウィンドウの自動スロットリングを備え、`ringo-shell-ui` のホットパス描画（ガラス背景・ガイド線・アナログ時計・ノッチ・各種ウィジェット）はすべて CPU 描画（Cairo）を介さない **純 GPU GSK レンダーノード** で滑らかに動作します。また、Chromium・Electron・Flatpak ブラウザ・Web ランチャー群にも GPU ラスタライズ／スムーズスクロール用フラグを標準適用しています。
- **純 Rust 製 Nix / NixOS ビルドシステム (`RNIX` / [`pkgs/rnix.nix`](pkgs/rnix.nix))**: システム既定の `nix.package`・ライブ ISO・週次プリビルド・パッケージ更新ツールに至るまで C++ Nix を **RNIX (`2.28.0-rnix`)**（Snix ベース、`apps/rnix-rs`）へ完全置換しています。`nix`・`nix-build`・`nix-instantiate`・`nix-store`（`--load-db` / `--dump-db` / `--register-validity` 含む）・`nix-env`・`nix-daemon`（systemd ソケット起動対応）・`nixos-rebuild`・`nixos-option`・`nixos-version` の 15 互換コマンドを単一の純 Rust バイナリでドロップイン提供し、**出力不変の数学的ビルド最適化**（自然ラン安定マージソート `builtins.sort` 最大 489.2 倍・Aho-Corasick `replaceStrings`・AVX2 SIMD 参照スキャン・Curve25519 バッチ署名検証・CPM 優先度スケジューラ＆Kahn パイプライン展開・SQLite CTE・Crane + `mold` ThinLTO）と C++ Nix ハッシュ・ストア DB 完全互換（差分テスト検証済み）を備えます。
- **Ringo 専用 Linux 7.4 カーネル v4-gpucc (`linux-ringo 7.4.0-ringo4-gpucc`)**: Windows 11 対応世代の `x86-64-v3` CPU（Intel 第 8 世代以降 / AMD Zen+・Zen 2 以降）に特化し、ARM/RISC-V/PowerPC/SoC/DeviceTree 等の非 x86 要素とレガシー周辺機器（旧 SCSI/HBA・幽霊 8250 UART・PC スピーカー・GSPCA・CAN/NFC/W1/FPGA/DSA・旧 FS 等）を徹底切断（`.config` `6,802` 項目 / `.ko.zst` `4,466` 本）。独自サブシステムをすべて**純 C** へ統一し（`CONFIG_RUST=n`・`LTO_NONE=y`・`UNWINDER_FRAME_POINTER=y`・`DEBUG_INFO_NONE=y`・`-pg/mcount` 無効のまま `rasdaemon`/`ananicy-cpp` 用最小トレース基盤を有効化、通常 PC・公開キャッシュでは CPU GCC 標準ビルドとしつつ `gpucc` ビルドにも互換）、**LZ4 bzImage 展開・並列メモリ初期化 (`DEFERRED_STRUCT_PAGE_INIT`)・NVMe/ext4/xHCI built-in 化・GPU 非同期並列プローブ・重量デバッグ機構撤去**による高速起動と、省電力デフォルト（`WQ_POWER_EFFICIENT_DEFAULT`・`PCIEASPM_POWERSAVE`・`SND_HDA_POWER_SAVE_DEFAULT=1`）を実装。数学最適化済み純 C 7 サブシステム（**BORE-C**〔MAD-Kalman 適応ヒステリシス・Minimax log2・EOQ 最適量子・凹クレジット〕・**Ringo GPU-C** / **連続 Lipschitz BORE-GPU Fair**〔32bit `IP_VERSION` シフト正規化・Radeon RX 7000+ RDNA3/4・GeForce RTX 3000+ `nouveau`＋プロプライエタリ KMS 調停（Rust `nova-core`/`nova-drm` 無効）・Intel Arc 全機種 `xe` 統一＋Win11 Intel iGPU Gen9.5–12 `i915` 最適化・VRAM/UMA BO ポリシー・Syncobj〕・**NTSYNC-C**〔Ski-Rental 適応スピン〕・**ZRAM-C**〔128 サンプル 3 特徴 popcnt エントロピーバイパス＆BORE 連動階層圧縮〕・**POWER-C**〔`ringo_teo` EWMA 学習＋3 段階減衰 C-state クランプ＋`NO_HZ_IDLE` tickless・階層 P-state〕・**BORE-IO**〔5 ドメイン・Little's Law PD 制御〕・**NET-C**〔`sch_fq` BORE-FQ 3 バンド分類〕）と `/dev/ntsync` ネイティブ有効化を両立します。
- **20×20 かじられていない Ringo エンブレム SSOT & 5 色アクセント自動同期**: [`ringo-emblem-grid.txt`](desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt) を単一ソースとして、メニューバー左上・`greetd` + `tuigreet` ログイン画面・Plymouth 起動画面・`fastfetch`・「このコンピュータについて」・ツアーガイド・GRUB 起動画面／対話型インストーラーまで統一し、Matugen 壁紙抽出配色または固定／手動テーマと 5 色アクセントをリアルタイム同期します。
- **洗練された初期デスクトップ設定 & 省メモリ二段 OOM 保護**: 起動直後のメモリ消費は **約 1.1〜1.5 GiB**。GPU 共有壁紙キャッシュ（`GpuWallpaperCache`）、GUI アプリの `app.slice` 分離、`session.slice` `MemoryLow`、`ringo-mm-tune`（MGLRU / mTHP / 予算拘束 KSM / `DAMON_RECLAIM`）、`ringo-zram-maintain`（ZRAM 3 階層再圧縮）、`systemd.oomd` + `earlyoom` の二段 OOM 保護、ネイティブ `ringo.portal` により RAM 8 GB ノート PC でも軽快・安定して動作します。初期設定から **ダークモード・Matugen 動的マルチカラー・デフォルトアプリアイコン & デフォルト Liquid Glass ウィジェット（16bit ピクセルアート切替対応）・外観透明度 61%・デフォルト壁紙 10 枚（`lofi-boy-landscape-3840x2160-15195.jpg` 既定＋EarthBound ミニマル壁紙追加）・すりガラス Liquid Glass ノッチ（ぼかしオン `22`/`44`・全モニター表示・天気地域「東京」初期連動・上部スクロール有効・初回 Fcitx5 通知抑止）・左端 28px 縦型バー（初期 2 段ワークスペース＋起動中アプリスイッチャー）・常時表示＆拡大率 2.5 の 5 項目 Dock（初期 5 アプリ固定）・自動タイリングモードオン・初期 5 ウィジェット（世界時計・時計・カレンダー・天気・よく使うアプリ ランチャー〔`A-Z・あ` 順対応〕）・Wi-Fi 有効・トラックパッドのナチュラルスクロール有効** ですぐに使い始められます。

<p align="center">
  <img src="docs/assets/screenshots/19-tuigreet-login.png" alt="greetd + tuigreet ログイン画面" width="100%" />
  <br />
  <sub><code>greetd</code> + <code>tuigreet</code> ログイン画面 — 20×20 Ringo エンブレムと 5 色アクセント自動同期パレットによる軽量 TUI ログイン</sub>
</p>

### 2. 初回起動ツアーガイド & AI エージェント標準搭載 & プロンプト駆動 Ringo SPモード

<p align="center">
  <img src="docs/assets/screenshots/09-welcome-tour.png" alt="Ringo ツアーガイド（初回起動ガイド）" width="100%" />
  <br />
  <sub>初回ログイン時に自動起動する Ringo ツアーガイド v2 (<code>ringo-tour-rs</code>) — 全 7 ステップでダーク／61% Liquid Glass 対応の実機スクリーンショット 11 枚とともに、特徴・デスクトップ操作方法・宣言的アプリ導入手順・初回アップデート・AI 保守プロンプト例・手動保守手順を案内</sub>
</p>

- **AI エージェント & Chromium & 機能追加版 VSCodium & Web アプリ 5 種 & 基本 Flatpak 9 種を初期搭載**: 標準構成（`#ringo` / `#ringo-8gb`）に、最初から **Chromium・機能追加版 VSCodium（Ringo テーマ連携・日本語化・Nix/JetBrains/Claude/Codex/Antigravity 拡張入り）・Codex・Claude Code・Antigravity（各 CLI およびデスクトップアプリ）・Chromium ベース Web アプリ 5 種（YouTube Desktop / Google Calendar / Maps / Photos / Kindle）** および **Google Chrome・LibreOffice・Adobe Reader・Obsidian・PDF Arranger・Xournal++・Ark・VLC・Screenshot** の基本 Flatpak 9 種を搭載しています。
- **薄いホスト Flake (`ringo.lib.mkHost`) × 検証済み `stable` チャネル × 自動プルーニング署名付きキャッシュ**: インストーラーが生成する `/etc/nixos/flake.nix` は `github:hatake716/ringo/stable` を参照するわずか 10 行のクリーン構成です。ホスト固有の設定は `local.nix`・`flatpak-apps.json`・`sp-mode-overrides.json`・`ringo-install.json`・`hardware-configuration.nix` に分離されており、リリースゲート CI（100% キャッシュヒット＆重いローカルビルド 0 件検証）を通過した更新だけを安全に取り込めます。

---

## インストール方法（ISO イメージからのインストール / Flake 導入）

> [!CAUTION]
> **【必ずお読みください：開発版・すべて自己責任】**
> Ringo OS は現在 **開発版** です。インストーラーによるディスク操作（パーティション分割／初期化／ブートローダー書換）やシステム更新に伴い、データの消失・既存 OS が起動しなくなるトラブル・ハードウェア非互換・インストール後の動作不具合が生じる可能性があります。
> **ISO イメージや Flake を用いたインストール、およびインストール後に発生するすべての不具合・損害への対処は、すべて自己責任で行ってください。**
> 導入前には必ず重要なデータを外部ドライブ等へバックアップしてください（初回試用には仮想マシンでの検証を強くおすすめします）。

### 動作要件・前提条件

| 項目 | 要件 / 推奨環境 |
|---|---|
| **アーキテクチャ / CPU** | `x86_64`（**`x86-64-v3`**: Windows 11 対応 Intel 第 8 世代以降 / AMD Zen+・Zen 2 以降、専用 Linux 7.4 カーネル要件） |
| **メモリ (RAM)** | **8 GB 以上**（省メモリビルド＆二段 OOM 保護により 8 GB ノート PC で実用動作） |
| **ストレージ** | **40 GB 以上**の空き容量（インストール先 SSD の `/mnt/nix/store` へ直接構築） |
| **ネットワーク** | **必須**（ネットインストール ISO のため、導入時に有線 LAN または Wi-Fi 接続が必要） |
| **USB メモリ** | **2 GB 以上**（ISO サイズ約 703 MiB） |
| **ブート方式** | UEFI（推奨・単独導入時は `/boot` ESP 1024 MiB）および Legacy BIOS / デュアルブート（GRUB2 + `os-prober`）両対応 |

---

### 方法 1（推奨）：配布 ISO イメージをダウンロードしてインストールする

[GitHub Releases (`installer-iso`)](https://github.com/hatake716/ringo/releases/tag/installer-iso) からビルド済みインストールメディア ISO をダウンロードして、USB メモリまたは仮想マシン（QEMU/KVM 等）からそのまま起動・インストールできます。

#### 1-1. ISO イメージとチェックサムのダウンロード

- **リリースページ**: [github.com/hatake716/ringo/releases/tag/installer-iso](https://github.com/hatake716/ringo/releases/tag/installer-iso)（[Releases Latest](https://github.com/hatake716/ringo/releases/latest)）
- **ISO イメージ（約 703 MiB / 1.5 GB 未満）**: [`ringo-installer-27.05.20261229.0a961f2-x86_64-linux.iso`](https://github.com/hatake716/ringo/releases/download/installer-iso/ringo-installer-27.05.20261229.0a961f2-x86_64-linux.iso)
- **SHA-256 チェックサム**: [`ringo-installer-27.05.20261229.0a961f2-x86_64-linux.iso.sha256`](https://github.com/hatake716/ringo/releases/download/installer-iso/ringo-installer-27.05.20261229.0a961f2-x86_64-linux.iso.sha256)
  - 期待値: `862e72b12e4440c10efda74788e910fbbb7f7914c25e7355568f3ba53aee681d`

ダウンロード後、破損や改ざんがないか SHA-256 を検証してください。

```bash
# Linux / macOS
sha256sum -c ringo-installer-27.05.20261229.0a961f2-x86_64-linux.iso.sha256
```

```powershell
# Windows (PowerShell)
Get-FileHash .\ringo-installer-27.05.20261229.0a961f2-x86_64-linux.iso -Algorithm SHA256
```

#### 1-2. USB メモリへ書き込む

- **Linux（NixOS / Debian / Ubuntu / Arch 共通）**

  ```bash
  # 接続した 2 GB 以上の USB メモリのデバイス名（例: /dev/sdX）を確認
  lsblk -d -o NAME,SIZE,MODEL,TRAN,RM

  # ISO を書き込み（/dev/sdX は必ず確認した USB デバイスへ置換・誤指定に注意）
  sudo dd if=ringo-installer-27.05.20261229.0a961f2-x86_64-linux.iso of=/dev/sdX bs=4M status=progress oflag=sync
  ```

- **Windows**
  - [Rufus](https://rufus.ie/)（書き込み方式の確認画面が出たら **「DD イメージモードで書き込む」** を選択）または [balenaEtcher](https://etcher.balena.io/) で 2 GB 以上の USB メモリへ書き込みます。

#### 1-3. インストールメディアからの起動と対話型導入の流れ

<p align="center">
  <img src="docs/assets/screenshots/13-installer-boot.png" alt="Ringo OS インストールメディア ピクセルアート GRUB 起動画面" width="100%" />
  <br />
  <sub>Ringo OS インストールメディア起動画面 — ピクセルアート Ringo エンブレム＆タイトルの専用 GRUB ブートメニュー（<code>Ringo 27.05 Installer</code>）</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/08-installer.png" alt="Ringo OS 対話型ターミナルインストーラー v1.5.1 確認画面" width="100%" />
  <br />
  <sub>Ringo OS 対話型ターミナルインストーラー v1.5.1（確認画面）— <code>linux-ringo 7.4 v3</code> カーネル・Win11 x86-64-v3 CPU 自動判定・標準搭載 AI エージェント＋Web アプリ 5 種＋基本 Flatpak 9 種・UEFI / Legacy BIOS 対応</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/21-installer-progress.png" alt="Ringo OS 対話型ターミナルインストーラー v1.5.1 ライブ進捗バー画面" width="100%" />
  <br />
  <sub>Ringo OS インストール実行画面 (v1.5.1) — 画面最下部に固定された 4 行のライブ進捗バー（DECSTBM）により、パッケージ取得・展開・ブートローダー構成の進行率と動作状況をリアルタイム確認</sub>
</p>

1. **USB メモリから PC を起動**: PC のブートメニューから USB メモリを選択して起動すると、専用ピクセルアート GRUB メニューを経て `cage + foot`（DRM 非対応環境は Linux VT へ自動フォールバック）上で外部クレート 0 の純 Rust 対話型インストーラー（**`ringo-installer` v1.5.7**）が自動起動します。ライブ環境自体は x86-64 PC 向け厳選ファームウェアと `linux-ringo 7.4 v4-gpucc`・PGO/BOLT 最適化済み `gitMinimal` 版 RNIX（C++ Nix 準拠エラーコード＋OS 言語別改善ガイド対応）で構成され、**約 703 MiB（1.5 GB 未満）** で軽快に立ち上がります。
2. **8 ステップの対話設定に回答**:
   - **Step 1 / 2**: 言語（日本語 / English）・キーボード配列（`jp` / `us` — 変更時は `cage` の XKB 配列も即座に再起動反映）
   - **Step 3**: ネットワーク接続（有線 LAN の `cache.nixos.org` / Ringo キャッシュ到達確認、またはスクロール＆電波強度順ソート対応の Wi-Fi スキャン／非公開 SSID／`nmtui`）
   - **Step 4 / 5 / 6 / 7**: タイムゾーン・地域・ユーザー名・管理者設定＆パスワード
   - **Step 8**: インストール先ディスク（**ディスク全消去・単独インストール**〔UEFI 時 `/boot` ESP 1024 MiB / FAT32 実効 1022 MiB〕、または既存 OS データを残す **空きパーティションへのデュアルブート導入**〔GRUB2 + `os-prober`・既存 `/boot/efi` 共有〕）
3. **最終確認 & 実行（`INSTALL` 入力）**: 確認画面で「インストールを開始する」を選び、安全確認として `INSTALL` と入力するとインストールが始まります。インストーラーは検証済み `github:hatake716/ringo/stable` を `cache.nixos.org` および `hatake716/ringo@nix-cache` からターゲット SSD（`/mnt/nix/store`）へ直接ダウンロード・展開するため、RAM 8 GB 環境でも tmpfs が枯渇しません。画面最下部の **固定 4 行進捗バー** で現在の進行状況を確認できます。
4. **再起動 & ログイン**: 完了後に USB メモリを抜いて再起動すると `greetd` + `tuigreet` ログイン画面が起動し、初回ログイン時に Ringo ツアーガイドが立ち上がります。

---

### 方法 2：ISO イメージを手元でビルドする

自分で Flake から ISO を生成したい場合は、以下のコマンドで同一のネットインストール ISO（`約 703 MiB`）をビルドできます。

- **前提**: `x86_64` 環境、空きストレージ 15〜20 GB 以上、メモリ 8 GB 以上（キャッシュから組み立てるため軽量）

- **NixOS の場合**:
  ```bash
  nix build github:hatake716/ringo#installer-iso
  # 出力先: result/iso/ringo-installer-*.iso
  ```

<details>
<summary>Windows（Docker Desktop / WSL2）・Debian / Ubuntu・Arch Linux での ISO ビルド手順を開く</summary>

#### Windows（Docker Desktop — ホスト・WSL2 へ Nix を個別導入せずビルド）

[Docker Desktop for Windows](https://www.docker.com/products/docker-desktop/)（WSL2 バックエンド有効）を起動し、PowerShell で実行します。

```powershell
mkdir -Force .\out
docker run --rm `
  -v ringo-nix-store:/nix `
  -v "${PWD}/out:/out" `
  nixos/nix:latest `
  sh -euxc 'nix --extra-experimental-features "nix-command flakes" --option sandbox false --option filter-syscalls false build github:hatake716/ringo#installer-iso --out-link /tmp/ringo-iso && cp -L /tmp/ringo-iso/iso/*.iso /out/ && chmod 0644 /out/*.iso'
```

出力先: `.\out\ringo-installer-*.iso`（キャッシュ削除: `docker volume rm ringo-nix-store`）

#### Windows（WSL2 Ubuntu + Nix パッケージマネージャー）

1. PowerShell（管理者）で WSL2 に Ubuntu を導入（必要に応じて `%USERPROFILE%\.wslconfig` に `memory=12GB` / `swap=8GB` 等を設定）:
   ```powershell
   wsl --install -d Ubuntu
   ```
2. Ubuntu (WSL2) ターミナルで Nix を導入（`systemd` 無効環境では `--no-daemon` を指定）:
   ```bash
   sudo apt update && sudo apt install -y curl xz-utils
   sh <(curl --proto '=https' --tlsv1.2 -L https://nixos.org/nix/install) --daemon
   ```
3. ターミナルを開き直してビルドし、Windows 側へコピー:
   ```bash
   nix --extra-experimental-features "nix-command flakes" \
     build github:hatake716/ringo#installer-iso
   cp -L result/iso/*.iso "/mnt/c/Users/<Windowsユーザー名>/Downloads/"
   ```

#### Debian / Ubuntu（Docker コンテナ推奨 / 直接 Nix 導入）

```bash
# 方法 A: Docker コンテナ（ホストへ Nix を入れない）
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

直接 Nix を導入する場合は `curl xz-utils` を入れて公式インストーラー後に `nix --extra-experimental-features "nix-command flakes" build github:hatake716/ringo#installer-iso` を実行してください。

#### Arch Linux（Docker / `pacman -S nix`）

```bash
# pacman から公式 nix を導入してビルド
sudo pacman -S --needed nix
sudo usermod -aG nix-users "$USER"
sudo systemctl enable --now nix-daemon.socket
# 一度ログインし直してから実行
nix --extra-experimental-features "nix-command flakes" \
  build github:hatake716/ringo#installer-iso
```

> **Tip**: Arch Linux は既定で `/tmp` が RAM 上の `tmpfs` のため、少メモリ環境では `sudo systemctl edit nix-daemon.service` で `Environment="TMPDIR=/var/tmp"` を追記して再起動すると `/tmp` 容量不足を防げます（Docker 方式でも Debian/Ubuntu と同じコマンドでビルドできます）。

</details>

---

### 方法 3：NixOS Flake で導入・検証する

#### 3-1. 薄いホスト Flake（`ringo.lib.mkHost` × 検証済み `stable` チャネル・インストーラー標準）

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

`/etc/nixos/local.nix`（独自追加パッケージ・設定）・`sp-mode-overrides.json`・`flatpak-apps.json`・`ringo-install.json`・`hardware-configuration.nix` をホスト側に保持したまま、OS 本体・デスクトップ・専用カーネル・独自パッケージ・ロック済み `nixpkgs` は検証済み `stable` チャネルから追従します。署名付きバイナリキャッシュ（`https://github.com/hatake716/ringo/releases/download/nix-cache`）はリリースゲート CI 通過時のみ `stable` へ昇格し、`cache-manifest.json` により旧世代アセットを自動整理します。

#### 3-2. 既存の NixOS Flake へ Ringo モジュールのみを導入する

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

#### 3-3. 独自アプリの個別ビルド & Flake 検証

```bash
# 例: Ringo Terminal / Files(RS) / ソフトウェアストア / ツアーガイド / システム管理 / X ビューアー
nix build github:hatake716/ringo#ringo-terminal-rs
nix build github:hatake716/ringo#ringo-files-rs
nix build github:hatake716/ringo#ringo-software-rs
nix build github:hatake716/ringo#ringo-tour-rs
nix build github:hatake716/ringo#system-manager-rs
nix build github:hatake716/ringo#x-viewer-rs

# Flake の構文・評価検証
nix flake check --no-build --no-update-lock-file
```

---

## Ringo 独自のデスクトップ操作ガイド

Ringo デスクトップ（`ringo-shell` + `ringo-shell-ui`）には、macOS の直感的な操作感と niri / Omarchy に着想を得た高速なキーボード＆ポインター操作を融合した独自機能を備えています。

### 1. 2 次元仮想デスクトップ & 全体ビュー & 左端アプリスイッチャー

<p align="center">
  <img src="docs/assets/screenshots/15-workspaces-overview.png" alt="2次元仮想デスクトップ全体ビュー" width="100%" />
  <br />
  <sub>2 次元仮想デスクトップ全体ビュー（<code>Super</code> 単押しまたはノッチ左端「全体ビュー」ボタン）— macOS Mission Control / Liquid Glass 風の 2D グリッド UI（144Hz 臨界減衰スプリングによる空間カメラズーム・GPU 角丸ミニチュア壁紙・多層シャドウ）に加え、左端 28px バー（アプリスイッチャー＆段切替）・右上の「<code>× 閉じる</code>」ボタンと各カード／空段の <code>×</code> 削除ボタンを備えます</sub>
</p>

- **2 次元全体ビュー（`Super` キー単押し / ノッチ左端「全体ビュー」ボタン）**: 初期状態から **縦 2 段（`段 1`, `段 2`）** と列（`Desktop 1-1`, `Desktop 1-2`, ...）の 2D グリッドを macOS 26 Liquid Glass スタイルと臨界減衰スプリングによる空間ズームアニメーションで表示し、一覧から各段・列をクリックで即座に切り替えられます。各仮想デスクトップカード左上の `×` で個別スペースを安全に閉じられ（開いていたウィンドウは閉じずに隣接デスクトップへ自動退避、行の最後なら段ごと整理）、空の複数スペース段の `×` 削除にも対応します。右上の **`× 閉じる`** ボタン・空き背景クリック・`Super`・`Esc` で閉じられ、各段右端 `+` で列追加、下端の **`+ 下に新しい段を追加`** で段追加、ドラッグで段・列をまたいだウィンドウ移動が可能です。
- **左端 28px 縦型バー（起動中アプリスイッチャー＋ワークスペース段切替）**: 画面左端にはトップバーと滑らかな凹コーナー（`20px`）で接続された **幅 28px の常設バー** を配置しています。上側には開いているアプリのアイコン一覧（**起動中アプリスイッチャー**・ウィンドウタイトルのツールチップ表示・最小化状態対応）を表示してワンクリックで即フォーカス切替でき、下側の段インジケーターや画面左端付近でマウスホイールを上下に回すだけでキーボードを使わず上下の段（ワークスペース行）を直感的に切り替えられます（トップバーの左・右スクロールによる横切替も初期有効）。
- **高速スペース移動**: `Super + スクロール`、`Super + Tab` / `Super + Shift + Tab`、`Super + 1〜0`（指定スペースへ切替）、`Super + Shift + 1〜0`（ウィンドウを移動＆追従）、`Super + Shift + Alt + 1〜0`（ウィンドウのみ静かに移動）に対応します。

### 2. Liquid Glass ノッチ & グラフィカル コントロールダッシュボード

<p align="center">
  <img src="docs/assets/screenshots/14-notch-dashboard.png" alt="展開ノッチ グラフィカル コントロールダッシュボード" width="100%" />
  <br />
  <sub>展開ノッチの「コントロール」タブ — ヘッダーの「全体ビュー」「アプリ」アクションに加え、CPU / RAM / GPU のアークゲージ＆スパークライン、Bento クイックトグル、音量・輝度スライダー、トレイインジケーターを統合</sub>
</p>

- **スリムなすりガラスノッチ、必要なときだけ展開**: 初期状態から **「すりガラス（Frosted）」ぼかし背景（閉 22 / 開 44）・全モニター表示** を有効化しており、通常時は 28px メニューバー上部中央に日付・時刻・トレイピークだけを静かに表示します（トップバー右端の重複時計や数値バッテリー残量は初期状態で非表示、初回インストール時に Fcitx5 の Wayland 診断通知が出ないよう抑止済み）。ノッチをクリックまたはホバーすると Liquid Glass ダッシュボードが滑らかに展開します。
- **ヘッダー即応アクション & タブ構成（`全体ビュー` / `アプリ` / `カレンダー`〔初期表示固定〕 / `コントロール` / `通知`）**:
  - **`全体ビュー`（左端）**: 2 次元仮想デスクトップ全体ビューをワンクリックで起動。
  - **`アプリ`（カレンダー左隣）**: Ringo Spotlight の全アプリ一覧をワンクリックで起動。
  - **`カレンダー`（初期表示固定）**: 時計・世界時計・ライブ天気予報（**システム設定「メニューバー」の天気予報地域とリアルタイム同期**・気温・天気・最高/最低・降水確率・体感・湿度・風速）・月間カレンダー・Google カレンダー予定を集約。
  - **`コントロール` / `通知`**: CPU・RAM・GPU のリアルタイムアークゲージ＆ライブスパークライン、Bento クイックトグル（Wi-Fi / Bluetooth / ファイル共有 / おやすみ / Night Shift / タイリングモード / スクリーンショット / 画面をロック）、音量・輝度スライダー、外観（ライト／ダーク／自動）即切替、再生中メディア操作、トレイインジケーター、および通知件数連動の通知履歴（＋電源メニュー＆設定ボタン）へ即アクセスできます。

### 3. Tile Assistant・自動タイリングモード・スナップレイアウト・スクラッチパッド

<p align="center">
  <img src="docs/assets/screenshots/02-terminal-and-files.png" alt="自動タイリングによる Ringo Terminal と Files(RS) の左右分割表示" width="100%" />
  <br />
  <sub>自動タイリングモードで左右分割表示した Ringo Terminal（左・ディレクトリツリーサイドバー展開・<code>Linux 7.4.0-ringo3</code> と薄いホスト <code>/etc/nixos/flake.nix</code> 表示）と Files(RS)（右・下部統合ターミナルペイン展開）</sub>
</p>

- **自動タイリングウィンドウモード（初期設定オン / `Super + L` で切替）**: 初期状態から有効になっており、ウィンドウが 1 枚のときは自動でワークエリア全体へ配置、2 枚以上開くと重なりなく自動で分割配置されます。ウィンドウ間の境界は連動リサイズに対応します。
- **手動スナップ & スナップレイアウト（`Super + Z`）**: フローティング運用時でも、`Super + Alt + 矢印`（または `Super + テンキー 1〜9`）で 1/2・1/4 タイルへ即座に配置可能。`Super + Z` でスナップレイアウト選択モーダルを開き、好みのグリッド配置をキーボードやクリックで選べます。
- **柔軟なウィンドウ操作**: `Super + T`（フローティング／タイリング個別切替）、`Super + J`（分割方向切替）、`Super + Shift + 矢印`（隣ウィンドウと入替／スナップ）、`Super + Shift + BackSpace`（ウィンドウ間隔 0px / 8px 切替）、`Super + -` / `=`（サイズ伸縮、`+Alt` で 25px 微調整、`+Ctrl` で 300px 大幅調整）、`Super + 右ドラッグ`（四隅対応リサイズ）。
- **スクラッチパッド & ピン留め & フルスクリーン Space**: `Super + Alt + S` で作業中のウィンドウをスクラッチパッドへ出し入れし、`Super + S` でどのスペースからでも瞬時に呼び出せます。`Super + O` で全ワークスペースへピン留め、`Super + F` で専用フルスクリーン Space へ切り替えられます。

### 4. キーボード音量／輝度 ライブ進捗バー OSD・拡大 Dock・13 種 Bento ウィジェット

<p align="center">
  <img src="docs/assets/screenshots/16-volume-osd.png" alt="キーボード音量操作時のライブ進捗バー OSD" width="100%" />
  <br />
  <sub>キーボードの音量キー／ミュートキー操作時に右上へ表示される Liquid Glass ライブ進捗バー OSD（パーセント表示付き）</sub>
</p>

- **ライブ進捗バー OSD**: キーボードの音量・ミュート・輝度キーを押すと、メニューバー直下右上に Liquid Glass スタイルの進捗バーと現在パーセントが即座に表示されます（`Super + Ctrl + Alt + T` で現在時刻 OSD も表示可能）。
- **常時表示・拡大 Dock・トップバー Ringo メニュー・グローバルメニュー**: 画面下部の透過 Dock は **常時表示**（自動非表示オフ・通知バッジオフ）かつ初期 5 項目（**Spotlight → ターミナル → システム設定 → システム管理 → Files(RS)**）＋ゴミ箱で構成され、デフォルトアプリアイコン（16bit ピクセルアート切替対応）・ホバー拡大率 2.5 倍・Liquid Glass 透明度 61%・ドラッグ並び替えに対応します。画面左上には 20×20 Ringo エンブレムメニュー（「このコンピュータについて」・ショートカット一覧・電源操作等）とアクティブアプリのグローバルメニューを備えます。
- **全 13 種類の Bento デスクトップウィジェット（初期 5 個配置） & マスター／ディテール エディタ**:
  - 初期配置ではデスクトップ左側に **世界時計・アナログ時計・月間カレンダー・ライブ天気予報**、右上に **よく使うアプリ ランチャー** の計 5 個の **デフォルト Liquid Glass ウィジェット**（16bit ピクセルアートへ切替可）を配置しています。
  - すべてのウィジェットは純 GPU GSK 描画で常駐ブラウザ不要・全ディスプレイ自動同期に対応し、編集モード切り替えなしの直接 D&D 移動（整列ガイド線＆`Shift` 一時グリッド吸着）・一括「自動整列」・継続的「グリッドに自動整列」・デスクトップ右クリック → **「ウィジェットを編集…」**（プレビュー付きマスター／ディテール個別設定ウィンドウ）から自在に追加・カスタマイズできます。

<details>
<summary>利用可能な全 13 種類のデスクトップウィジェット一覧を見る</summary>

| 種類 | 主な機能・特徴 |
|---|---|
| **時計 / 世界時計** | システム時刻連動アナログ時計（中サイズでデジタル並記）と、DST 対応最大 3 都市の IANA 世界時計（最大 9 都市構成編集可）。 |
| **カレンダー / 天気** | GOA + Google Calendar API v3 連動月間予定表示と、システム設定「メニューバー」と地域同期する Open-Meteo ライブ天気（15 分自動更新）。 |
| **アプリランチャー** (`app-launcher`) | iPhone 風の連続横スクロール・8 方向自由リサイズ（最小 `96×96`〜全画面）・アイコン長押し D&D 並び替え（ジグル＆隙間押し広げ）。Spotlight 連動「よく使う順」と JIS X 4061 準拠 **「`A-Z・あ` 順」** 自動配列・起動／終了時の連続スクワークル角丸スプリングアニメーションに対応。 |
| **AI 共有記憶グラフ** (`memory-graph`) | `agent-memory` の知識グラフを 2D Barnes-Hut 増分力学グラフでリアルタイム表示。`inotify` 監視＋「想起／追加／更新」のソナーパルス波紋、8 方向リサイズ、拡大縮小、ダブルクリックでの詳細画面起動に対応。 |
| **音楽プレイヤー** (`ipod`) | `cliamp-daemon`・Music アプリと双方向連携する純クリックホイール操作の音楽プレイヤー。小・中・大 3 サイズと 4 種の筐体カラー（シルバー／ブラック／クラシックホワイト／リキッドグラス）に対応。 |
| **スクリーンタイム** (`screen-time`) | フォーカス中ウィンドウのアプリ別画面使用時間を 1 秒精度で計測し、ドーナツ／24 時間積み上げ棒グラフを表示（システム設定「アプリケーション」のダッシュボードと双方向リアルタイム連動）。 |
| **株価・市況** (`stocks`) | Yahoo Finance から代表的な株式指数・為替相場・暗号資産（最大 6 件）の価格・前日比・スパークラインを 15 秒ごとに非同期更新。 |
| **AI 残り利用枠** (`ai-quota`) | Antigravity・Codex・Claude Code・OpenCode の残り利用枠（%）とリセット時刻を 30 秒ごとにリアルタイム表示。 |
| **リマインダー / 写真 / バッテリー** | ローカル JSON 保存のチェックリスト、指定フォルダ画像の 30 秒スライド表示、UPower 本体・周辺機器バッテリー残量表示。 |

</details>

### 5. Ringo Spotlight・検索対応キーボードショートカット一覧 & キャプチャ / OCR

<p align="center">
  <img src="docs/assets/screenshots/18-shortcuts-overlay.png" alt="検索対応キーボードショートカット一覧 (Super+K)" width="100%" />
  <br />
  <sub><code>Super + K</code> でいつでも呼び出せる検索対応キーボードショートカット一覧オーバーレイ（Omarchy 準拠・システム設定から自在にカスタマイズ可能）</sub>
</p>

- **`Super + K` で迷わない操作体系**: すべての組み込みショートカットは `Super + K` のオーバーレイでキーワード検索でき、右下の「システム設定で変更...」から好きなキーへ変更できます（`Super + Alt + K` で Tmux ショートカット一覧も表示可能）。
- **主要キーボードショートカット早見表**:

| カテゴリ | ショートカット | 動作 |
|---|---|---|
| **コア・検索** | `Super`（単押し） | 2 次元仮想デスクトップ全体ビュー |
| | `Super + Space` / `Super + Alt + Space` | Ringo Spotlight 統合検索 / 全アプリ一覧 |
| | `Super + Return` / `Super + Shift + F` | Ringo Terminal を開く / Files(RS) を開く |
| | `Super + K` / `Super + Alt + K` | キーボードショートカット一覧 / Tmux 一覧 |
| | `Super + W` / `Super + Q` / `Alt + F4` | アクティブウィンドウを閉じる（`Ctrl+Alt+Delete` で全閉） |
| | `Super + Esc` / `Super + Alt + Esc` | システムメニュー / 強制終了ダイアログ |
| | `Super + Ctrl + L` / `Super + I` | 画面をロック / 日本語入力切替 (Fcitx5) |
| **タイリング・ウィンドウ** | `Super + L` | タイリングウィンドウモード ON/OFF |
| | `Super + 矢印` / `Super + Shift + 矢印` | 方向フォーカス移動 / ウィンドウ入替・スナップ |
| | `Super + Alt + 矢印` / `Super + Z` | 半分スナップ / スナップレイアウト選択モーダル |
| | `Super + T` / `Super + J` / `Super + F` | フローティング切替 / 分割方向切替 / フルスクリーン Space |
| | `Super + S` / `Super + Alt + S` | スクラッチパッド表示切替 / 出し入れ |
| | `Super + O` / `Super + M` / `Super + D` | 全スペースへピン留め / 最小化 / デスクトップ表示 |
| | `Super + -` / `Super + =` | ウィンドウサイズ縮小・拡大（`+Shift` 高さ、`+Alt` 微調整） |
| **ワークスペース** | 画面左端マウスホイール上下 | 2 次元仮想デスクトップの段（縦方向）を切替 |
| | `Super + Tab` / `Super + Shift + Tab` | 次／前のスペースへ移動（`Super + Ctrl + Tab` で直前へ戻る） |
| | `Super + 1〜0` / `Super + Shift + 1〜0` | 指定スペースへ切替 / ウィンドウ移動（`+Alt` で静かに移動） |
| **外観・パネル・通知** | `Super + Shift + Space` | トップバー表示切替 |
| | `Super + Shift + Ctrl + Space` | ライトモード / ダークモード即時切替 |
| | `Super + Ctrl + Space` / `Super + Ctrl + O` | 外観設定を開く / コントロールセンター切替 |
| | `Super + Ctrl + V` / `Super + Ctrl + H` | クリップボード履歴 / システム管理を開く |
| | `Super + ,` / `Super + Shift + ,` | 最新通知を閉じる / すべての通知を閉じる |
| **キャプチャ・録画** | `Print` | 全画面スクリーンショット |
| | `Shift + Print` / `Super + Ctrl + C` | 範囲選択スクリーンショット / 囲んで検索 (OCR) |
| | `Alt + Print` | 画面録画 (GPU Screen Recorder) |

---

## Ringo 独自アプリの特徴

Ringo の標準デスクトップアプリ群は、すべて **純 Rust + GTK4 / libadwaita（Liquid Glass & アクセントカラー同期対応・30 クレート統合ワークスペース [`desktop/ringo/apps/Cargo.toml`](desktop/ringo/apps/Cargo.toml)）** で内製されており、一貫した操作感と低メモリ消費を実現しています。

### 1. Ringo Spotlight（`spotlight-rs`）

<p align="center">
  <img src="docs/assets/screenshots/05-spotlight.png" alt="Ringo Spotlight（統合検索・全アプリ一覧・AI 質問）" width="100%" />
  <br />
  <sub>Ringo Spotlight — デフォルトアイコン表示の初期搭載アプリ一覧（AI 共有記憶・Antigravity・ChatGPT・Chromium・Claude・Files(RS) 等）・ファイル検索・音楽再生・アクション・設定ジャンプ・AI 質問を単一オーバーレイに統合</sub>
</p>

- **1 つの検索バーで OS 全体を横断操作**: アプリ起動（利用頻度・履歴学習付き）、高速ローカルファイル検索、ミュージック再生・曲検索、数式計算、システムアクション（再起動・ロック等）、システム設定パネルへのダイレクトジャンプ、Web 検索を瞬時に実行します。
- **AI 質問モード内蔵**: 右上のトグルとドロップダウン（Claude Code 等）を切り替えるだけで、デスクトップ上のどこからでも即座に AI へ質問を投げられます。

### 2. Files(RS)（`ringo-files-rs`）

- **高機能な既定ファイルマネージャー**: GTK4 / libadwaita 製の高速ネイティブ実装（5 クレート）。アイコン・リスト・カラム表示、左ドラッグによる矩形複数選択、カラータグ、お気に入り、ドラッグ＆ドロップ、クラウドアカウント連携、`Space` キーによる **Quick Look** プレビュー、`zstd` / `7z` 等に対応した圧縮・スマート展開を備えます。
- **リサイズ可能な下部統合ターミナルペイン & 構造化操作ログ**: **`Ctrl + \`` または `F4`**（あるいは下部バーの「ターミナル」ボタン）でウィンドウ下部に純 Rust ターミナルドロワーを展開できます。**「ターミナル」「操作ログ」「分割」** の 3 モード切替、現在のフォルダとの自動 `cd` 同期（**フォルダ連動**）、選択中ファイルパスのワンクリック挿入（**パスを挿入**）、外部 Ringo Terminal への切り出しに対応します。
- **システム完全統合**: `files-rs.portal`（ファイル選択ポータル）および `org.freedesktop.FileManager1` D-Bus を提供し、ブラウザや各種アプリのファイル選択・フォルダ表示までネイティブに担います。

### 3. Ringo Terminal（`ringo-terminal-rs`）

- **Ghostty 互換の純 Rust 既定端末**: `ringo-vt` / `ringo-pty` / `ringo-term-config` / `ringo-term-widget` / `ringo-terminal-app` の 5 クレートで構成され、Zig や libvte に一切依存しません。GTK4 / GSK による滑らかな描画と Liquid Glass 透過・Ringo アクセントカラー自動同期を備えます。
- **ルート〜CWD ディレクトリツリーサイドバー（`Ctrl + Shift + B`）**: シェル統合（fish / bash / zsh の OSC 7・OSC 133）と連動し、`/` から現在の作業ディレクトリまでの階層を左サイドバーへリアルタイム表示。ディレクトリ移動や構成確認を視覚的に行えます。
- **ペイン分割・タブ・検索・コマンドパレット・画像表示**: 常時閉じるボタン付きの統合タブバー（`Ctrl + Shift + T` で追加）、左右分割（`Ctrl + Shift + O`）、上下分割（`Ctrl + Shift + E`）、ペインズーム、端末内検索（`Ctrl + Shift + F`）、コマンドパレット（`Ctrl + Shift + P`）、およびディレクトリツリーサイドバー開閉状態の永続化・Kitty グラフィックプロトコルに対応します。

### 4. Ringo ソフトウェア（`ringo-software-rs`）

<p align="center">
  <img src="docs/assets/screenshots/03-software-store.png" alt="Ringo ソフトウェアストア（Flathub カタログ）" width="100%" />
  <br />
  <sub>Ringo ソフトウェア — App Store 風の GTK4/libadwaita UI で Flathub の 3,400 件以上のアプリを高速閲覧し、NixOS 宣言ファイル（<code>/etc/nixos/flatpak-apps.json</code>）として安全に導入・管理</sub>
</p>

- **`gnome-software` を完全置換する宣言的 Flatpak ストア**: Flatpak AppStream データをローカル高速解析し、起動直後から Flathub の 3,400 件超のアプリ一覧・カテゴリ別コレクション（創作・仕事・遊ぶ・開発・学ぶ・つながる）・ヒーローバナー・スクリーンショットカルーセルを表示します。
- **NixOS と矛盾しない宣言的バックエンド**: 通常の命令的 `flatpak install` は NixOS 再構築時に元へ戻ってしまいますが、Ringo ソフトウェアはアプリ追加・削除・リモート設定を **`/etc/nixos/flatpak-apps.json`** へ原子的に書き込み、`nix build` ＋ `nixos-rebuild switch` で反映（失敗・キャンセル時は自動ロールバック）するため、OS アップデートをまたいでも導入アプリが完全に維持されます。

### 5. システム設定（`system-settings-rs`）

<p align="center">
  <img src="docs/assets/screenshots/04-system-settings-appearance.png" alt="システム設定（外観・テーマパレット）" width="100%" />
  <br />
  <sub>システム設定「外観」 — ダークモード既定・動的マルチカラー／手動 100 テーマ・アプリアイコン＆ウィジェットスタイル切替（デフォルト／16bit ピクセルアート）・Liquid Glass 透明度 61%・デフォルト壁紙 10 枚をリアルタイム同期</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/20-system-settings-menubar.png" alt="システム設定（メニューバー & 天気予報設定）" width="100%" />
  <br />
  <sub>システム設定「メニューバー」 — Ringo 独自 28px メニューバー・ノッチ設定に加え、ノッチのカレンダーとデスクトップ天気ウィジェットへ即時同期する共有「天気予報」地域設定（55 地域プリセット＋Open-Meteo 都市名検索）を搭載</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/10-system-settings-sp-mode.png" alt="システム設定（Ringo SPモード 一覧）" width="100%" />
  <br />
  <sub>システム設定「システム → Ringo SPモード」 — 標準搭載 AI エージェント起動導線と 17 カテゴリのワークステーション拡張メニュー</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/11-system-settings-sp-mode-prompt.png" alt="システム設定（Ringo SPモード AI 依頼プロンプト）" width="100%" />
  <br />
  <sub>Ringo SPモード詳細 — 各カテゴリをクリックすると、実機調査から宣言的構成・ビルド検証まで指示済みの AI エージェント依頼プロンプトを表示し、目的別（導入／見直し／無効化）に自動切替＆ワンクリックコピー可能</sub>
</p>

- **全 21 パネルを単一 GTK4 アプリへ統合（Ringo 独自仕様へ完全統一）**: Wi-Fi・Bluetooth・ネットワーク・通知（全体設定＋アプリごとの通知を統合）・アプリケーション（**スクリーンタイム・ダッシュボード**〔今日 24 時間／過去 7 日間グラフ、ウィジェットワンクリック追加、リセット〕＋既定アプリ／バックグラウンド実行／デバイス権限監視統合）・サウンド・システム・**ソフトウェアアップデート**・外観・**メニューバー／ノッチ／天気予報**・アクセシビリティ・デスクトップと Dock・画面（最大 4 台モニターのドラッグ＆ドロップ配置＆ライブ適用対応）・ロック画面・プライバシー・オンラインアカウント・キーボード・マウス・トラックパッド・プリンター・省エネルギーを 1 つの画面から検索・設定できます。
- **メニューバー & 共有天気予報地域設定（「メニューバー」パネル）**: 28px 上部バーの色合い（外観の「透明度」と連動）・自動非表示＆領域利用・全画面時のノッチ連動非表示・画面上端スクロール切替・ノッチ各種表示/タブ順序/背景ぼかし/表示モニターに加え、**「天気予報」セクション**（全国 47 都道府県庁所在地＋主要 8 都市の 55 プリセット選択、Open-Meteo ジオコーディングによる自由都市名検索、バックグラウンド自動更新トグル）を備え、設定変更をノッチのカレンダータブとデスクトップ天気ウィジェットの両方へリアルタイム反映します。
- **自在な外観カスタマイズ**: 壁紙から自動抽出する Matugen 動的マルチカラー配色、固定アクセント、**100 種類の人気カラーテーマ**（Tokyo Night / Catppuccin / Kanagawa / Flexoki / Gruvbox / Oxocarbon 等）、アプリアイコン＆デスクトップウィジェットのスタイル切替（デフォルト / 16bit ピクセルアート）、Liquid Glass 透明度（既定 61%）・Dock 拡大率（既定 2.5 倍）＆個別透明度調整、厳選デフォルト壁紙 **10 枚**を備え、全自作アプリ・ノッチ・端末・ログイン画面まで一斉同期します。
- **プロンプト駆動 Ringo SPモード（17 カテゴリ）**: GPU 最適化（Intel / AMD / NVIDIA・単体/デュアル）・高メモリ高速ビルド・増設ディスク＆MD RAID (0/1/5/6/10)・周辺機器/冷却制御/BlendFarm・有線 LAN/SSH/通信監視・Tailscale・Dropbox / Google Drive・オンラインアカウント・仮想化（Docker / KVM / VFIO + Looking Glass / VirGL）・ローカル LLM（Strata / OpenCode）・Steam ゲーム・Sunshine・Android 連係・PipeWire エコーキャンセル・Android 開発・制作/開発/ゲーム追加アプリ群の全 17 項目について、実機診断付きプロンプトをワンクリックコピーして AI エージェントへ渡すだけで安全に導入・最適化できます。

### 6. システム管理（`system-manager-rs`）

<p align="center">
  <img src="docs/assets/screenshots/07-system-manager.png" alt="システム管理（アクティビティ → 概要・プロセスモニター）" width="100%" />
  <br />
  <sub>システム管理「アクティビティ」 — 全 8 セクションを統合し、比例 UI スケーリング対応の CPU コア別負荷・RAM/スワップ・履歴グラフ・負荷の高いプロセス Top 5 に加え、グラフィカル htop プロセスモニターを内蔵</sub>
</p>

- **8 セクション統合 & 比例 UI スケーリング対応のシステム監視＆制御センター**: ウィンドウサイズ（タイリング小窓〜全画面）に応じてタイポグラフィ・余白・グラフが自動で読みやすく拡大縮小する比例スケーリングを備えています。
  - **アクティビティ（概要 / プロセス）**: CPU コア別使用率・温度・RAM/スワップ内訳・マルチ GPU（VRAM / 温度 / 使用率）・ローカル LLM（Strata）・ストレージ使用量の 1 秒更新ダッシュボードに加え、**グラフィカル htop プロセスモニター**を統合（ツリー表示・スレッド/カーネル/フルパス切替・PID/ユーザー絞込・詳細表示・シグナル送信・nice 優先度・CPU アフィニティ設定対応）。
  - **ファンコントロール（Fan Studio）**: 汎用 hwmon センサー監視とグラフィカルなファンカーブ編集に対応。
  - **AI サービスの利用枠**: 各種 AI エージェントの利用状況を一覧確認。
  - **通信セキュリティ & 速度測定（通信の状況 / 送信の詳細 / 受信の詳細 / 不審な通信 / 通信速度の測定）**: 外向き・着信パケットのリアルタイム監視、接続詳細ダイアログ、不審通信アラート検知、Cloudflare HTTPS による回線速度測定（下り/上り/履歴保存）を 1 アプリに集約しています。

### 7. 標準ユーティリティ（テキストエディター・電卓・画像/PDF ビューアー・このコンピュータについて）

<p align="center">
  <img src="docs/assets/screenshots/06-apps-suite.png" alt="標準 Rust/GTK4 アプリ群（関数電卓・テキストエディター）" width="100%" />
  <br />
  <sub>純 Rust + GTK4/libadwaita 製の標準アプリ群 — 関数モード搭載「電卓」（左）とマルチタブ対応「テキストエディター」（右）</sub>
</p>

- **テキストエディター（`ringo-text-editor-rs`）**: マルチタブ編集、検索・一括置換バー、行番号・文字数/行数/エンコーディング表示、Liquid Glass ヘッダーを備えた軽快な日常エディター。
- **電卓（`ringo-calculator-rs`）**: 標準電卓と **関数電卓モード**（`sin`/`cos`/`tan`/`ln`/`log`/`√`/`xʸ`/`π`/`e`/`ans`・DEG/RAD 切替）をワンクリック切替。数式のキーボード直接入力・計算履歴・結果ワンクリックコピーに対応。
- **画像ビューアー（`ringo-image-viewer-rs`）**: 高速なフィット／ズーム表示、90 度回転、同一ディレクトリ内画像の連続ギャラリー送り、解像度・ファイルサイズ HUD 表示に対応。
- **PDF ビューアー（`ringo-pdf-viewer-rs`）**: Poppler ネイティブ描画による鮮明な表示、幅フィット／ページフィット／手動ズーム、本文検索バー、目次・サムネイルサイドバーを搭載。
- **このコンピュータについて（`about-this-computer-rs`）**: 左上 Ringo エンブレムメニューから起動し、機種・CPU・GPU・メモリ・起動ディスク容量・Ringo OS バージョン・Wayland コンポジタ・`Linux 7.4.0-ringo4-gpucc` カーネル情報を一目で確認できます。

### 8. メディア・連係・AI 共有記憶アプリ（ミュージック・ファイル共有・Android ミラーリング・AI 共有記憶）

<p align="center">
  <img src="docs/assets/screenshots/17-custom-apps-continuity.png" alt="独自アプリ群（ミュージック & AI 共有記憶マネージャー）" width="100%" />
  <br />
  <sub>自動タイリングで分割表示したヘッドレス音楽デーモン連携＆専用設定対応の「ミュージック」（左）と、4 つの AI エージェント間の知識のつながりを可視化・GitHub 同期する「AI 共有記憶（グラフビュー）」（右）</sub>
</p>

- **ミュージック（`cliamp-music-rs` / `cliamp-daemon-rs`）**: GTK4 フロントエンド＋ヘッドレス Rust 音楽デーモンの分離構成。ローカル楽曲ライブラリ・YouTube Music・Spotify プレイリストインポート・トップチャート・ラジオ・歌詞パネル・再生キュー・プリセット付きイコライザー/DSP・折りたたみ透過ミニプレイヤー／フルスクリーン表示に加え、**専用設定画面**（Spotify OAuth / Soloist・YouTube Music Cookie ＆ ブラウザプロファイル同期）を備え、MPRIS2・デスクトップ音楽プレイヤーウィジェット・ノッチ・Spotlight とも双方向連動します。
- **AI 共有記憶（`agent-memory-rs` / `agent-memory-manager-rs`）**: 本 PC に搭載された **Claude Code・Codex・OpenCode・Antigravity** の 4 つの AI エージェントが互いの記憶を横断検索し、共有ノートへ知識を蓄積できる MCP サーバー・CLI・GUI マネージャー（詳細: [`docs/AGENT-MEMORY.md`](docs/AGENT-MEMORY.md)）。GUI から全ツールの記憶検索・訂正ノート作成・履歴/ゴミ箱復元・秘密情報スクラブ・**Obsidian 風の全体／ローカルグラフビュー（`Ctrl + G`・タイムラプス再生・バックリンク対応）**・**JSON エクスポート／インポート（`Ctrl + Shift + E` / `Ctrl + Shift + I`）**・**専用の GitHub 自動バックアップ設定＆ 3 ステップガイド画面（`Ctrl + Shift + B`・Private リポジトリ検証＆`inotify` 自動プッシュ対応）** を行えます。
- **ファイル共有（`airdrop-rs`）**: LAN 内の **LocalSend** および **KDE Connect** 端末を単一ウィンドウへ一覧表示し、ファイルを端末アイコンへドラッグ＆ドロップするだけでスマートフォンや他 PC と即座にファイル送受信できます（`Super + Ctrl + S`）。
- **Android ミラーリング（`android-mirroring-rs`）**: OSS `android-tools`（ADB）＋ `scrcpy` をベースに、Android 端末の画面ミラーリング・仮想カメラ（連係カメラ）化・Tailscale 経由の自動接続を GUI で簡単に制御します。
- **Web アプリ専用ランチャー群**: `google-calendar-rs`・`google-maps-rs`・`google-photos-rs`・`kindle-rs`・`youtube-desktop-rs`（Ringo Liquid Glass UI・動的アクセントカラーライブ同期・GPU スムーズスクロール対応）により、主要 Web サービスを独立アプリウィンドウ＆ショートカットから軽快に起動できます。

### 9. その他のスタンドアロン独自アプリ & OS 保守ツール（`apps/`・`pkgs/`）

| パッケージ名 | 特徴・役割 |
|---|---|
| `linux-ringo` | Ringo 専用 Linux 7.4 カーネル v4-gpucc (`7.4.0-ringo4-gpucc`・ソース定義は `pkgs/linux-ringo/source.json`・`update-kernel.py` と `build-kernel-candidate.yml` による最新安定版の自動ビルド＆キャッシュ配布対応・Win11 x86-64-v3 限定・非 x86/レガシー切断・LZ4+並列ページ初期化+GPU 非同期プローブ高速起動・純 C 統一〔`CONFIG_RUST=n`・`LTO_NONE=y`・CPU GCC 標準ビルド＆`gpucc` 互換プロファイル〕・数学最適化純 C 7 サブシステム〔`BORE-C` (MAD-Kalman)・`Ringo GPU-C` (`IP_VERSION` 正規化/`nouveau`+プロプライエタリ調停/`xe`+`i915`・VRAM/UMA 保護)・`NTSYNC-C` (Ski-Rental)・`ZRAM-C` (128 サンプルエントロピーバイパス)・`POWER-C` (`ringo_teo`/tickless EDP)・`BORE-IO` (5 ドメイン PD 制御)・`NET-C` (`sch_fq` BORE-FQ)〕・`/dev/ntsync`) |
| `rnix` | Snix ベースの純 Rust 製 Nix / NixOS ビルドシステム (`2.28.0-rnix`・15 互換 CLI & `nix-daemon`・C++ Nix 準拠エラーコード＆OS 言語別診断ガイダンス・出力不変の数学的ビルド最適化・C++ Nix ハッシュ完全互換) |
| `ringo-installer-rs` | 対話型ターミナルインストーラー **v1.5.7**（外部クレート 0 の純 Rust・8 ステップ対話・スクロール＆電波順 Wi-Fi 接続・DECSTBM 固定 4 行進捗バー・選択言語の RNIX 診断伝播・デュアルブート対応・Win11 CPU 判定・SSD 直接ビルド＆薄いホスト Flake 生成） |
| `x-viewer-rs` | GTK4 + WebKitGTK 6.0 製マルチカラム X ビューアー（Ringo Liquid Glass UI 統合・投稿コンポーザー・ライト/ダーク両対応・`Super + Shift + X`） |
| `cleanup-temp-rs` | 一時ファイル・キャッシュを並列集計し安全に整理する高速 CLI（`cleanup-temp`） |
| `package-update-rs` | 独自パッケージの台帳検証・並列更新チェック・ハッシュ更新・GitHub 同期エンジン（`package-update`） |
| `elecom-mouse-rs` / `steel-legend-rgb-rs` | ELECOM IST PLUS マウス設定 GUI/CLI・ASRock B550M Steel Legend 照明制御 GUI/CLI |
| `services-rs` / `kdeconnect-rs` | 各種常駐トレイ・ファン制御・通信監視・VM 制御・非 Qt 純 Rust KDE Connect デーモン |
| `strata-rs` / `steam-dual-gpu` / `googlebook-vm-rs` / `claude-desktop` | ローカル LLM（Strata）・OpenCode / NixOS MCP ツール、デュアル GPU Steam ラッパー、VM ホスト制御、Claude デスクトップアプリ |

---

## アプリの新規インストール方法

Ringo OS は NixOS ベースの **宣言的システム** です。導入したアプリが OS アップデートや再構築時に消えたり壊れたりしないよう、用途に応じて次の **3 つの公式手順** を使い分けます。

> **重要**: 一般的な Linux のような命令的コマンド（`nix-env -i` や素の `flatpak install`）は宣言構成と不整合を起こすため使用しません。必ず以下のいずれかの宣言的方法で導入してください。

### 方法 1（GUI・最も手軽）：「Ringo ソフトウェア」ストアから導入する

日常的なデスクトップアプリ（Firefox・Slack・Discord・Blender・GIMP・Obsidian 等）は、標準搭載の **「Ringo ソフトウェア」** からワンクリックで導入するのが最も簡単です。

1. `Super + Space`（Spotlight）またはアプリ一覧から **「ソフトウェア」** を開きます。
2. 初回のみ「カタログを取得」をクリックして Flathub の最新カタログを読み込みます。
3. 欲しいアプリを検索またはカテゴリから選び、**「入手」** をクリックして管理者パスワードを入力します。
4. 内部で **`/etc/nixos/flatpak-apps.json`** へ自動的に宣言追記され、`nix build` → `nixos-rebuild switch` まで自動完了します（途中でキャンセル・失敗した場合は自動ロールバックされるため安全です）。

### 方法 2（推奨・CLI ツール / システム連携 / SP 拡張）：標準搭載 AI エージェントへ依頼する

開発ツール・CLI パッケージ・サービス設定を伴うアプリ・ハードウェア最適化は、初期搭載の **Claude Code・Codex・Antigravity**（アプリ一覧または `/etc/nixos` で開いた端末から `claude` / `codex` / `agy`）へ依頼することを強く推奨します。

- **汎用アプリ追加プロンプト例**（`〇〇` に入れたいアプリ名を入れて貼り付け）：

```text
この PC の Ringo OS（/etc/nixos）に、アプリケーション「〇〇（例: VS Code / Inkscape / ripgrep）」を新しくインストールしてください。

1. `/etc/nixos/flake.nix`・`/etc/nixos/local.nix`・`/etc/nixos/flatpak-apps.json` を確認し、すでに導入済みでないか調べてください。
2. NixOS パッケージ（`/etc/nixos/local.nix` の `environment.systemPackages`）と Flatpak（`/etc/nixos/flatpak-apps.json`）のどちらが最適か判断し、理由を説明して確認を取ってください。
3. 承認後、重複宣言を避けて該当ファイルへ宣言的に追記し、`nix flake check --no-build --no-update-lock-file /etc/nixos` と事前ビルドで成功を検証したうえで、最後に実行すべき `sudo nixos-rebuild switch` コマンドを案内してください。
```

- **GPU 最適化・仮想化（Docker / KVM）・Steam・ストレージ増設・制作/開発アプリ群のまとめて導入**:
  **「システム設定 → システム → Ringo SPモード」** を開き、該当カテゴリをクリックして表示される専用プロンプトをコピーして AI エージェントへ渡してください。

### 方法 3（手動・上級者向け）：`/etc/nixos/local.nix` または `flatpak-apps.json` を編集して反映する

インストーラーで導入された環境では、ホスト固有の追加設定はすべて **`/etc/nixos/local.nix`**（Nix パッケージ・NixOS 設定）と **`/etc/nixos/flatpak-apps.json`**（Flatpak アプリ）に分離されており、OS アップデート後もそのまま保持されます。

1. **Nix パッケージを追加する場合（`/etc/nixos/local.nix`）**:

   ```nix
   { config, lib, pkgs, ... }:

   {
     environment.systemPackages = with pkgs; [
       ripgrep
       fzf
       jq
     ];
   }
   ```

2. **Flatpak アプリを宣言追加する場合（`/etc/nixos/flatpak-apps.json`）**:
   `userApps`（ユーザー単位）または `systemApps`（システム全体）配列に Flathub の App ID（例: `"org.mozilla.firefox"`）を追記します。

3. **検証 → 事前ビルド → 反映の 3 ステップで安全に適用**:

   ```bash
   # ① Flake 構文・評価チェック（システム切り替えなし）
   nix flake check --no-build --no-update-lock-file /etc/nixos

   # ② 事前ビルド確認（SPモード有効時は #ringo-sp を指定）
   nix build --no-link --no-update-lock-file \
     /etc/nixos#nixosConfigurations.ringo.config.system.build.toplevel

   # ③ システムへ反映（問題なければ切り替え）
   sudo nixos-rebuild switch --flake /etc/nixos#ringo --no-update-lock-file
   ```

> **Note**: `/etc/nixos` を Git 管理している環境で新しく `.nix` ファイルを作成した場合は、Flake に認識させるため事前に `git -C /etc/nixos add -N <新規ファイルパス>` を実行してください。また、`system.stateVersion = "25.05"` および `home.stateVersion = "25.05"` は変更しないでください。

---

## ソフトウェアアップデートによる保守作業のやり方

<p align="center">
  <img src="docs/assets/screenshots/12-software-update.png" alt="システム設定（ソフトウェアアップデート — ThinClient 構成）" width="100%" />
  <br />
  <sub>システム設定「ソフトウェアアップデート」（最新インストーラー導入機）— 検証済み <code>stable</code> チャネルへの一括システム更新・Flatpak 個別更新・直前世代へのワンクリックロールバックに対応</sub>
</p>

### 1. 初回起動時に最初に行う推奨手順

インストールメディア作成以降のセキュリティ修正や最新改善を取り込むため、**初回起動後にネットワークへ接続し、最初にソフトウェアアップデートを実行する**ことを強く推奨します。

1. 画面上部のノッチ（コントロールタブ）または **「システム設定 → Wi-Fi / ネットワーク」** でインターネットへ接続します（有線 LAN は自動接続）。
2. Dock の **システム設定**（または初回ツアーガイド内のボタン）から **「ソフトウェアアップデート」** を開きます。
3. **「システムアップデート（推奨）」** の右にある **「システムを更新」** ボタンをクリックし、管理者パスワードを入力します。

### 2. GUI「ソフトウェアアップデート」の仕組みと各メニューの役割

最新インストーラーで導入したマシン（薄いホスト Flake / `ThinClient` モード）では、現在の適用プロファイル（`#ringo` / `#ringo-sp`）・`nixpkgs` リビジョン・`Ringo OS チャネル`（`stable`）が表示され、次の 3 つの保守操作を **0〜100% 進捗バー＋ライブ PTY ターミナルログ** を見ながら安全に実行できます。

| 操作項目 | 実行内容と安全機構 |
|---|---|
| **システムアップデート（推奨）** | ① 空きディスク容量チェック＆`nix build --dry-run` による重いローカルビルド防止ガードを実施<br>② 検証済み `github:hatake716/ringo/stable` チャネルへステージング更新し、署名付きバイナリキャッシュ（`hatake716/ringo@nix-cache`）と `cache.nixos.org` から高速に事前ビルド<br>③ ビルドが 100% 成功した後にのみ `/etc/nixos/flake.lock` を原子的更新し、`local.nix`・`flatpak-apps.json`・`sp-mode-overrides.json` を保持したまま `nixos-rebuild switch` を実行<br>④ あわせて user / system の Flatpak アプリも最新化 |
| **Flatpak** | OS 再構築を行わず、user / system 両スコープの Flatpak アプリのみを最新へ更新します。 |
| **前の世代へ戻す（ロールバック）** | 万一アップデート後に不具合が発生した場合、ワンクリックで直前の正常な NixOS システム世代へ即座に復元します（PC 起動時のブートメニューからも過去の正常世代を選んで起動可能です）。 |

> **Note**: リポジトリ全体を複製した開発環境（`DevRepo` モード）でも画面上の操作項目は統一されており、「システムアップデート（推奨）」から `nixpkgs`・`home-manager`・`Ringo独自パッケージ`・`Flatpak`・`nixos-rebuild switch` を一括実行します。

### 3. 日常の定期保守（AI エージェント依頼 & CLI リファレンス）

OS の通常更新は GUI の「ソフトウェアアップデート」だけで完結しますが、月 1 回程度の健全性点検や古い世代・キャッシュの掃除も、AI エージェントまたは端末から簡単に行えます。

- **AI エージェント向け 定期保守プロンプト例**:

```text
この PC の Ringo OS（/etc/nixos）について、日常の保守メンテナンスを実施してください。

1. まず読み取り専用で現状を診断してください:
   - `systemctl --failed` および `systemctl --user --failed` で異常サービスがないか確認
   - `df -h /` でディスク空き容量と Nix ストア使用量を確認
   - `nix flake check --no-build --no-update-lock-file /etc/nixos` で設定の整合性を確認
2. 異常があれば原因と対処案をわかりやすく報告してください。
3. 古い NixOS 世代（14 日より前）の整理や不要キャッシュ削除の安全手順（`sudo nix-collect-garbage --delete-older-than 14d`、`cleanup-temp` 等）を提案し、私の確認を取ってから進めてください。
```

- **CLI による手動保守コマンド（上級者向け）**:

```bash
# 1. 上流 Ringo (stable) チャネルのロック更新 → 事前ビルド → 反映（SPモード時は #ringo-sp）
sudo nix flake update ringo --flake /etc/nixos
nix build --no-link --no-update-lock-file \
  /etc/nixos#nixosConfigurations.ringo.config.system.build.toplevel
sudo nixos-rebuild switch --flake /etc/nixos#ringo --no-update-lock-file

# 2. Flatpak アプリの更新
flatpak update -y

# 3. サービスの健全性確認と起動時エラーログ確認
systemctl --failed ; systemctl --user --failed
journalctl -p err -b --no-pager

# 4. 14 日より古い世代と不要キャッシュの掃除・Nix ストア最適化
sudo nix-collect-garbage --delete-older-than 14d
nix store optimise
cleanup-temp

# 5. 【緊急ロールバック】問題が出たら直前の正常世代へ即時復元
sudo nixos-rebuild switch --rollback
```

---

## ディレクトリ構成

```text
.
├── flake.nix / flake.lock      # Flake 定義（lib.mkHost / nixosModules / overlays / packages / legacyPackages.cacheExtras / checks）
├── configuration.nix           # Ringo OS エントリポイント
├── lib/
│   ├── mk-host.nix             # 薄いホストビルダー（ringo.lib.mkHost）
│   └── install-config.nix      # インストール設定 (ringo-install.json) ローダー
├── desktop/ringo/              # Ringo デスクトップ環境本体（core / shell / extensions / apps [30 クレート] / modules / ui / themes / wallpapers / docs）
├── apps/                       # RNIX (rnix-rs)・インストーラー (v1.5.7)・周辺機器設定・X ビューアー・常駐サービス・OS ツール群
├── pkgs/                       # 独自パッケージレシピ (56 件)・RNIX (rnix.nix)・専用カーネル (linux-ringo v4-gpucc)・パッチ・検証チェック
├── modules/                    # Ringo OS 汎用 NixOS モジュール & SPモード定義
├── profiles/ringo-sp.nix       # Ringo SPモード有効化プロファイル
├── installer/iso.nix           # 1.5 GB 未満（約 703 MiB）ハイブリッド UEFI / Legacy BIOS ネットインストールメディア定義
├── home/ringo-user.nix         # 汎用ユーザー向け Home Manager 設定
├── tests/                      # インストーラー・ホスト互換フィクスチャ・単体テスト
└── docs/                       # ドキュメント・Ringo マーク・特徴紹介スライド 4 枚・実機スクリーンショット 21 枚（docs/assets/*, AGENT-MEMORY.md）
```

---

## ライセンス

Copyright © 2026 hatake716

このリポジトリ全体および結合配布物は **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** のもとで公開されています。全文は [`LICENSE`](LICENSE) を参照してください。

各コンポーネントはそれぞれの `Cargo.toml` / 同梱ライセンスファイルに記載のライセンス（いずれも `GPL-3.0-or-later` 互換）に従います。

| ライセンス | 主な対象コンポーネント |
|---|---|
| **GPL-3.0-or-later** | `ringo-shell-rs`（コンポジタ・UI・IPC）、`ringo-liquid-glass-rs`、`ringo-menu-bar-rs`、`ringo-global-menu-rs` |
| **GPL-3.0-only** | `rnix`（[`apps/rnix-rs`](apps/rnix-rs/LICENSE)・Snix ベースの純 Rust Nix/NixOS ビルドシステム） |
| **GPL-2.0-or-later** | `ringo-dock-rs`、`apps/steel-legend-rgb`（[`COPYING`](apps/steel-legend-rgb/COPYING)） |
| **MIT** ([`LICENSES/MIT.txt`](LICENSES/MIT.txt)) | `ringo-common`、`ringo-tools-rs`、`ringo-notch-rs`、`ringo-files-rs`、`ringo-terminal-rs`、`gtk-apps-rs`（`system-settings`・`system-manager`・`ringo-software`・`ringo-tour` 等）、`spotlight-rs`、`music-rs`、`web-launchers-rs`、`ringo-installer-rs`、`x-viewer-rs`、`elecom-mouse`、`services-rs`、`cleanup-temp-rs`、`package-update-rs`、`steam-dual-gpu-rs`、`strata-rs` 等 |

※ `pkgs/` 配下の外部パッケージレシピ・パッチおよびサードパーティ製資産・壁紙・テーマは、各アップストリームのライセンスに従います。
