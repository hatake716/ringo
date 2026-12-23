<div align="center">

<img src="docs/assets/ringo-mark.svg" alt="Ringo Emblem" width="136" height="136" />

# Ringo

**純 Rust 製 Wayland コンポジタ × Liquid Glass UI × 自作 GTK4 アプリ群を備えた NixOS ベースのデスクトップ環境 & OS ディストリビューション**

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
  <sub>Ringo デスクトップ全体 — かじられていない 20×20 Ringo エンブレム・ノッチ・Liquid Glass ウィジェット・透過 Dock・動的カラー同期</sub>
</p>

**Ringo** は、`gnome-shell`・`mutter`・`gjs`・`gnome-session`・`gnome-settings-daemon`・`nautilus`・`gnome-control-center`・`gnome-software` などの GNOME ランタイムを一切使わず、**純 systemd ユーザーセッション（`ringo-session`）＋ Smithay 0.7 ベースの純 Rust Wayland コンポジタ（`ringo-shell`）＋ GTK4 layer-shell デスクトップ UI（`ringo-shell-ui`）＋純 Rust / GTK4・libadwaita 製標準アプリ群**で構成されたデスクトップ環境および NixOS ディストリビューションです。

> **Note**: このリポジトリは開発用リポジトリから Ringo 環境・汎用 OS モジュール・独自アプリ群のみを自動抽出・サニタイズして一方向同期している公開リポジトリです。

---

## Ringo 環境の特徴と機能

### 1. 純 Rust Wayland コンポジタ & Liquid Glass デスクトップ

- **GNOME ランタイム完全脱依存**: `ringo-session` → `org.ringo.Shell@user.service` → `ringo-session.target` の純 systemd ユーザーセッションで、`ringo-shell`（Smithay 0.7）と `ringo-shell-ui`（GTK4 layer-shell）が直接起動します。
- **20×20 かじられていない Ringo エンブレム統一 & 5 色アクセント同期**: [`ringo-emblem-grid.txt`](desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt) を単一ソース（SSOT）として、メニューバー左上・`greetd` + `tuigreet` ログイン画面・Plymouth 起動画面・`fastfetch`・「このコンピュータについて」・対話型インストーラーまで統一適用し、5 色アクセントを自動同期します。
- **Liquid Glass・ノッチ・Dock・ウィジェット**: ライト/ダーク両対応のリアルタイム GLES Liquid Glass シェーダー、カレンダー・メディア連動ノッチ、拡大・ドラッグ＆ドロップ並び替え対応の透過 Dock、時計・カレンダー・天気・世界時計のデスクトップウィジェットを備えます。
- **省メモリ & 二段 OOM 保護**: GPU ごと単一共有の壁紙キャッシュ（`GpuWallpaperCache`）、GUI アプリの `app.slice` 分離、`systemd.oomd` + `earlyoom` の二段 OOM 保護、ネイティブ `org.freedesktop.impl.portal.Background`（`ringo.portal`）とアプリ別通知制御により、RAM 8 GB ノート PC でも軽快かつ安定して動作します。

---

### 2. 自動タイリング・Files(RS)・Ringo Terminal

<p align="center">
  <img src="docs/assets/screenshots/02-terminal-and-files.png" alt="Files(RS) と Ringo Terminal の自動タイリング表示" width="100%" />
  <br />
  <sub>自動タイリングで左右分割表示した Files(RS)（左）と純 Rust 既定端末 Ringo Terminal（右）</sub>
</p>

- **Tile Assistant & タイリングウィンドウモード**: ウィンドウ 1 枚なら自動最大化、複数枚なら重なりなく自動分割するタイリングモードと Snap Assist / 連動リサイズをコンポジタにネイティブ実装しています。
- **Files(RS) (`ringo-files-rs`)**: GTK4 + libadwaita 製の既定ファイルマネージャー。`files-rs.portal`（ファイル選択ポータル）と `org.freedesktop.FileManager1` D-Bus、`Space` キー Quick Look、zstd / 7z 圧縮・スマート展開、左ドラッグ矩形複数選択、クラウド連携、D&D、「端末で開く」に対応します。
- **Ringo Terminal (`ringo-terminal-rs`)**: Ghostty 互換の純 Rust 実装（4 クレート: `ringo-vt` / `ringo-pty` / `ringo-term-config` / `ringo-terminal-app`、Zig / libvte 非依存）。GTK4/GSK 描画、Liquid Glass、Ringo アクセントカラー自動同期、タブ・スプリット、fish / bash / zsh シェル統合（OSC 7 / 133）、Kitty グラフィックプロトコルに対応します。

---

### 3. Ringo ソフトウェア（App Store 風ソフトウェアストア）

<p align="center">
  <img src="docs/assets/screenshots/03-software-store.png" alt="Ringo ソフトウェアストア" width="100%" />
  <br />
  <sub>Ringo ソフトウェア — Flatpak AppStream / Flathub 対応の GTK4/libadwaita ソフトウェアストア</sub>
</p>

- `gnome-software` を完全置換する Rust + GTK4/libadwaita 製の既定ソフトウェアストア（`org.ringo.Software`）。
- Flatpak AppStream のローカル高速解析により起動直後から Flathub のアプリ一覧・カテゴリ別コレクション・ヒーローバナー・スクリーンショットカルーセルを表示し、インストール・起動・更新・削除をネイティブ UI で完結できます。

---

### 4. システム設定・外観カスタマイズ & 17 機能 Ringo SPモード

<p align="center">
  <img src="docs/assets/screenshots/04-system-settings-appearance.png" alt="システム設定（外観・テーマパレット）" width="100%" />
  <br />
  <sub>システム設定「外観」 — ライト/ダーク/自動・動的アクセント・100 種類のカラーテーマ・Liquid Glass 透過度・デフォルト壁紙 9 枚</sub>
</p>

- **アプリ内完結の統合システム設定 (`system-settings-rs`)**: 外観・メニューバー・ノッチ・デスクトップと Dock・ディスプレイ・ネットワーク・Bluetooth・サウンド・通知・アプリごとの通知（バックグラウンド実行と双方向同期）・キーボード・オンラインアカウント・プリンター・電源・システム・**ソフトウェアアップデート**（Flatpak / nixpkgs / Ringo独自パッケージ / 一括のワンクリック更新＋`nixos-rebuild switch`、進捗バー＆ライブターミナル表示）を 1 つの GTK4 アプリで統合管理します。
- **自在な外観とカラー同期**: 壁紙から自動抽出する Matugen 動的配色、固定アクセント、100 種類の人気カラーテーマ（Tokyo Night / Catppuccin / Kanagawa / Flexoki / Gruvbox / Oxocarbon 等）、アプリアイコンスタイル切替（デフォルト / アクセント連動 16bit ピクセルアート）、デフォルト壁紙 9 枚を備え、全自作 GTK4 アプリ・ノッチ・端末・ログイン画面までリアルタイム同期します。
- **AI エージェント標準搭載 & プロンプト駆動の Ringo SPモード (`modules/ringo-profile.nix`)**:
  - 既定（`#ringo` / `#ringo-8gb`）は RAM 8 GB ノート PC でも軽快に動く省メモリ構成でありながら、**Chromium・Codex・Claude Code・Antigravity（各 CLI およびデスクトップアプリ）** を最初から搭載しています。
  - GPU 最適化（Intel / AMD / NVIDIA）・複数マウント & MD RAID (0/1/5/6/10)・GPU 連動 VM 加速（VFIO + Looking Glass / VirGL 3D）・Steam ゲーム環境・ローカル LLM（Strata）・分散レンダー（BlendFarm）・冷却/周辺機器・制作/開発追加アプリなどの全 17 カテゴリは、システム設定「システム → Ringo SPモード」から項目をクリックして表示される **AI エージェント依頼プロンプト** を Codex / Claude Code / Antigravity へ渡すだけで、お使いの PC 実機に合わせた安全な診断・編集・検証まで一貫して構成できます。

---

### 5. Ringo Spotlight（統合検索・AI 質問ランチャー）

<p align="center">
  <img src="docs/assets/screenshots/05-spotlight.png" alt="Ringo Spotlight" width="100%" />
  <br />
  <sub>Ringo Spotlight — アプリ・ローカルファイル・音楽・アクション・設定・Web・AI 質問を単一オーバーレイで検索</sub>
</p>

- **Ringo Spotlight (`spotlight-rs` / `nix-spotlight`)**: ネイティブ高速ローカルファイル検索、アプリ起動履歴・利用頻度学習、音楽再生検索、電卓・システムアクション、各種設定へのダイレクトジャンプ、AI エージェントへの質問を Liquid Glass オーバーレイ 1 つで実行できます。

---

### 6. 標準 Rust/GTK4 アプリ群 & システム管理

<p align="center">
  <img src="docs/assets/screenshots/06-apps-suite.png" alt="Ringo テキストエディターと電卓" width="100%" />
  <br />
  <sub>純 Rust + GTK4/libadwaita 製の標準アプリ群（テキストエディター / 関数電卓）</sub>
</p>

<p align="center">
  <img src="docs/assets/screenshots/07-system-manager.png" alt="システム管理（アクティビティモニター）" width="100%" />
  <br />
  <sub>システム管理 — CPU・メモリ・マルチ GPU・ローカル LLM・ストレージ監視、ファン制御、通信セキュリティを統合</sub>
</p>

- **標準アプリをすべて純 Rust + GTK4/libadwaita で内製**: テキストエディター（マルチタブ・検索置換）、関数電卓、画像ビューアー、Poppler PDF ビューアー、このコンピュータについて、**初回起動ツアーガイド（Ringo ツアーガイド）**、ミュージック（GTK4 UI + ヘッドレス `cliamp-daemon-rs`）、AirDrop（LocalSend / KDE Connect 統合）、Android ミラーリング、AI エージェント共有記憶マネージャー（[`docs/AGENT-MEMORY.md`](docs/AGENT-MEMORY.md)）。
- **システム管理 (`system-manager-rs`)**: CPU・RAM・マルチ GPU（VRAM / 温度 / 使用率）・ローカル LLM（Strata）・ストレージをリアルタイム監視するアクティビティ画面に加え、汎用 hwmon ファン曲線制御（Fan Studio）・AI 利用枠・送受信パケット監視・不審通信検知・通信速度測定を 1 つのアプリに統合しています。

---

### 7. ハイブリッド UEFI / Legacy BIOS 対話型インストーラー

<p align="center">
  <img src="docs/assets/screenshots/08-installer.png" alt="Ringo OS 対話型ターミナルインストーラー" width="100%" />
  <br />
  <sub>Ringo OS 対話型ターミナルインストーラー（外部クレート 0 の純 Rust 実装・16 GB USB 対応ハイブリッド ISO）</sub>
</p>

- **オフライン完結対応のハイブリッド ISO (`#installer-iso`)**: 起動すると `cage + foot`（DRM 非対応環境は Linux VT へ自動フォールバック）上で 20×20 Ringo エンブレム＆大型 `Ringo` ロゴ付きの対話型インストーラー（`ringo-installer` v1.3.0）が立ち上がります。
- 7 ステップの質問（言語・キーボード配列・タイムゾーン・地域・ユーザー/管理者設定・パスワード・ディスク選択）に答えるだけで、Chromium・Codex・Claude Code・Antigravity（CLI & デスクトップ）入りのクリーンな汎用 Ringo Flake を `/etc/nixos` へ **100% オフラインで導入完結**できます。既存データがあるディスクでは**ディスク全消去**または**空きパーティション／未割り当て領域を選んでのデュアルブート導入（GRUB2 + `os-prober`・既存 ESP `/boot/efi` 共有）**を選択でき、起動後は「システム設定 → システム → Ringo SPモード」の AI プロンプトから PC に合わせた拡張を依頼できます。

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
| `system-settings-rs` | システム設定 — 外観・ディスプレイ・ネットワーク・Bluetooth・キーボード・ノッチ・ソフトウェアアップデート・SPモード等を統合管理 |
| `system-manager-rs` | システム管理 — リソース監視・ファン制御・通信セキュリティ統合アプリ |
| `about-this-computer-rs` | このコンピュータについて |
| `ringo-calculator-rs` | 電卓（GTK4/libadwaita・関数計算対応） |
| `ringo-text-editor-rs` | テキストエディター（GTK4/libadwaita・マルチタブ） |
| `ringo-image-viewer-rs` | 画像ビューアー（GTK4/libadwaita） |
| `ringo-pdf-viewer-rs` | PDF ビューアー（GTK4/libadwaita + Poppler） |
| `cliamp-music-rs` / `cliamp-daemon-rs` | ミュージック GTK4 フロントエンド & ヘッドレス音楽再生デーモン |
| `airdrop-rs` | AirDrop（LocalSend / KDE Connect 統合） |
| `android-mirroring-rs` | Android ミラーリング GUI |
| `agent-memory-rs` / `agent-memory-manager-rs` | AI エージェント共有記憶 MCP サーバー・CLI・GUI マネージャー（[`docs/AGENT-MEMORY.md`](docs/AGENT-MEMORY.md)） |
| `google-calendar-rs` / `google-maps-rs` / `google-photos-rs` / `kindle-rs` / `youtube-desktop-rs` | Web アプリ専用 Chromium ランチャー群 |

### スタンドアロン独自アプリ・OS ツール (`apps/`)

| パッケージ名 | 概要 |
|---|---|
| `ringo-installer-rs` | Ringo OS 対話型ターミナルインストーラー（純 Rust・外部クレート 0） |
| `x-viewer-rs` | X ビューアー（GTK4 + WebKitGTK 6.0、ライト/ダーク両対応） |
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

> **前提条件・推奨スペック**
> - 対象アーキテクチャ: **x86_64 (amd64)**
> - 空きストレージ: **40〜50 GB 以上**（ビルド中間キャッシュ + 出力 ISO 約 8.3 GiB）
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

書き込んだ USB メモリから PC を起動すると、対話型インストーラーが自動で立ち上がります。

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
| **MIT** ([`LICENSES/MIT.txt`](LICENSES/MIT.txt)) | `ringo-common`、`ringo-tools-rs`、`ringo-notch-rs`、`ringo-files-rs`、`ringo-terminal-rs`、`gtk-apps-rs`、`spotlight-rs`、`music-rs`、`web-launchers-rs`、`ringo-installer-rs`、`x-viewer-rs`、`elecom-mouse`、`services-rs`、`cleanup-temp-rs`、`package-update-rs`、`steam-dual-gpu-rs`、`strata-rs` 等 |

※ `pkgs/` 配下の外部パッケージレシピ・パッチおよびサードパーティ製資産・壁紙・テーマは、各アップストリームのライセンスに従います。
