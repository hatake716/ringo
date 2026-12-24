# Ringo デスクトップ環境 アーキテクチャ

Ringo は `gnome-shell`・`mutter`・`gjs`・`gnome-session`・`gnome-settings-daemon`・`colord`・`nautilus`・`gnome-control-center`・`gnome-software`・`xdg-desktop-portal-gnome`・`localsearch` および旧 GNOME Shell 拡張パッケージ 19 本をランタイムクロージャから除去し、純 systemd ユーザーセッション＋純 Rust Wayland コンポジタ（`ringo-shell`, Smithay 0.7）＋ GTK4 layer-shell UI（`ringo-shell-ui`）＋ `greetd` / `tuigreet` へ移行完了した独自デスクトップ構成（`/etc/nixos/desktop/ringo/`）です。

## ディレクトリ構成

| パス | 役割 |
|---|---|
| `desktop/ringo/default.nix` | 統一エントリポイント（`core/`・`ui/qt-theme.nix`・`modules/` を統合） |
| `desktop/ringo/core/` | `default.nix`（セッション・グリーター配線のみ）、`modules/`（`tuigreet.nix`・`ringo-session.nix`・`greeter-units.nix`）、`schemas/`（`org.gnome.{shell,mutter,settings-daemon}.compat.gschema.xml`）。旧 GNOME 51 凍結 / `core/pkgs/` / `pkgs.ringoCore` / `gnome-software` オーバーレイ・パッチは廃止済み |
| `desktop/ringo/shell/` | 3 ディレクトリ: 純 Rust コンポジタ・UI・IPC（`ringo-shell-rs/`）、共通契約クレート（`ringo-common/`、`keybindings.rs` 含む）、補助・検証ツール群（`ringo-tools-rs/`）。旧 `ringo-shell-hotpath-rs/`・`ringo-shell-relays/` は廃止済み |
| `desktop/ringo/extensions/` | 11 ディレクトリ: 旧拡張パッケージ 19 本（`pkgs/ringo-extension-*.nix`・`pkgs/lib/extensions.nix`・`pkgs.ringoExtensions`・`desktop/ringo/extensions/default.nix`）および旧 GNOME Shell JS/FFI 実装は削除済み。現在は `ringo-shell-rs` が組み込む Rust コアクレート参照元（`dock-core` / `lg-core` / `menubar-core` / `global-menu-core` / `notchnux-core` / `notchnux-prefs`）・`pkgs/ringo-schemas.nix` のスキーマ定義元・ショートカット JSON 資産・`ringo-desktop/lib/{glass/palette.js,appearance.js}`・Ringo エンブレム SVG 等のみを保持 |
| `desktop/ringo/apps/` | 21 ディレクトリ: Ringo 統合デスクトップアプリ群 & 資産（Files(RS)・Ringo Terminal (`ringo-terminal-rs`)・Ringo Spotlight・`gtk-apps-rs/`（16 クレート: システム設定・システム管理・初回起動ツアーガイド (`ringo-tour`)・AI 共有記憶・Android ミラーリング・ソフトウェアストア・電卓・テキストエディター・画像/PDF ビューアー等）・ミュージック・AirDrop・Web ランチャー（Google カレンダー含む）） |
| `desktop/ringo/modules/` | 統合アプリ・起動画面・連係・トレイ・ファン制御の NixOS モジュール（`default.nix` + 9 モジュール） |
| `desktop/ringo/ui/` | 凍結アートワーク資産（`assets.nix` + `frozen-assets.json`）、共通デザイントークン（`tokens.json`）、GTK/Kvantum/fcitx5/KDE テーマ生成（`theme-assets.nix`）、フォント（`fontconfig.nix`）、Qt テーマ（`qt-theme.nix`）、dconf 宣言・適用（`dconf-settings.nix`, `dconf-defaults.nix`, `apply.nix`）、日本語翻訳（`ja/*.po`）、GTK プローブテスト（`tests/`）。旧 `shell-theme.nix`・旧パッチ群は削除済み |
| `desktop/ringo/themes/` | `ringo-gtk3.css`, `ringo-gtk4.css`, `ringo-app-store/`, `fcitx5-ringo*`, `kde-colors/`, `plymouth-ringo/`, `settings-icons/`, `tray-icons/` |
| `desktop/ringo/docs/` | `ARCHITECTURE.md`, `APPEARANCE.md`, `DESKTOP-FILES.md`, `DESKTOP-WIDGETS.md` |

## 名前空間・セッション・スキーマ

- **Wayland セッション（純 systemd）**: `ringo`（[`pkgs/ringo-shell-rs.nix`](../../../pkgs/ringo-shell-rs.nix) 同梱の `bin/ringo-session`、`share/wayland-sessions/ringo.desktop`、`lib/systemd/user/org.ringo.Shell@user.service`、`lib/systemd/user/ringo-session.target`、`DesktopNames=Ringo`）
- **Nix パッケージ名前空間**:
  - `pkgs.localPackages.ringo-shell-rs`（Smithay 0.7 コンポジタ `ringo-shell`・GTK4 layer-shell UI `ringo-shell-ui`・`ringo-session`・`ringo-notch-prefs`）
  - `pkgs.localPackages.ringo-schemas`（独立 GSettings スキーマ集約）
  - `pkgs.localPackages.ringo-tools-rs`（外観反映・`tuigreet` 同期・dconf 移行・検証ツール群）
  - `pkgs.localPackages.ringo-files-rs`（Files(RS)、`files-rs.portal`、`org.freedesktop.FileManager1`）
  - `pkgs.localPackages.ringo-{calculator,text-editor,image-viewer,pdf-viewer,software,terminal,tour}-rs`、`pkgs.localPackages.google-calendar-rs`
  - 旧 `pkgs.ringoCore` / `pkgs.ringoExtensions` / `gnome-software` オーバーレイは廃止済み。
- **GSettings スキーマ集約 (`pkgs/ringo-schemas.nix`)**: 互換スキーマ 3 本（`org.gnome.{shell,mutter,settings-daemon}.compat.gschema.xml`）＋ Ringo スキーマ 10 本 ＋ override 4 本を統合コンパイルし、Rust アプリ参照用の互換パス（`share/gnome-shell/extensions/desktop@ringo.local/schemas`、`share/gnome-shell/extensions/liquid-glass@ringo.local`）を提供します。
- **補助バイナリ（Rust: `desktop/ringo/shell/ringo-tools-rs`）**: `apply-ringo-desktop`, `ringo-appearance-apply`, `ringo-tuigreet-theme-sync`, `ringo-normalize-app-icons`, `ringo-apply-helper`, `ringo-build-tool`（`audit-core` 含む）, `ringo-verify`
- **主要テーマ名**: `Ringo-{Light,Dark}`, `Ringo-Icons-{Light,Dark,Base,Base-Light,Base-Dark,Normalized}`, `Ringo-Cursor-{Light,Dark}`, `RingoLight`/`RingoDark`（Kvantum・KDE）, `ringo-glass`/`ringo-glass-light`（fcitx5）, `ringo`（Plymouth・サウンド）

### 命名境界ポリシーと互換レイヤー

- **Ringo 専有の公開 API・設定スキーマ・バイナリ**: すべて `org.ringo.*` / `ringo-*` を使用します（`desktop/ringo/` 配下で旧 `macos-appearance-apply` や `org.gnome.shell.extensions.*` が意図外の箇所に残っていないことを `checks.ringo-contracts` が検証）。
- **保持する内部 CSS / DOM クラス名**: 既存テーマ CSS との契約（`.macos-control-center`, `.macos-notification-center`, `.pulsar-status-menu-content`, `-pulsar-panel-tint`, `#NotchNux` 等）は破壊的変更を避けるため意図的に維持し、色・透明度の基準値は `desktop/ringo/ui/tokens.json` と `desktop/ringo/extensions/ringo-desktop/lib/glass/palette.js` の一致を CI チェックで担保します。
- **固定ハッシュ管理**: `desktop/ringo/ui/frozen-assets.json` で 3 資産リポジトリ（`gtk`, `icons`, `sound`）を `"policy": "frozen"` として管理します。

## `desktop/ringo/extensions/`（11 ディレクトリ）の現在の役割

旧 GNOME Shell 拡張パッケージ 19 本は廃止されており、現在は以下の 11 ディレクトリが Rust コアクレート参照元・GSettings スキーマ定義元・共通資産として機能しています。

| ディレクトリ | 現在の役割 |
|---|---|
| `ringo-control-center` | スキーマ定義元（`org.ringo.shell.extensions.control-center.layout`） |
| `ringo-desktop` | 共通デスクトップスキーマ定義元（`org.ringo.shell.extensions.desktop{,.widgets}`）、契約検証用 `lib/glass/palette.js`・`lib/appearance.js` |
| `ringo-desktop-icons-rs` | スキーマ定義元（`org.ringo.shell.extensions.desktop-icons`） |
| `ringo-dock-rs` | `ringo-shell-rs` 組込み Rust クレート（`dock-core`）、スキーマ定義元（`org.ringo.shell.extensions.dock`）および override 資産 |
| `ringo-fullscreen-space` | スキーマ定義元（`org.ringo.shell.extensions.fullscreen-space`） |
| `ringo-global-menu-rs` | `ringo-shell-rs` 組込み Rust クレート（`global-menu-core`）、スキーマ定義元（`org.ringo.shell.extensions.global-menu`）、アプリ別ショートカット JSON 資産 |
| `ringo-liquid-glass-rs` | `ringo-shell-rs` 組込み Rust クレート（`lg-core`）、スキーマ定義元（`org.ringo.shell.extensions.liquid-glass`）、override / `tint-strength-keys` 互換資産 |
| `ringo-menu-bar-rs` | `ringo-shell-rs` 組込み Rust クレート（`menubar-core`） |
| `ringo-notch-rs` | `ringo-shell-rs` 組込み Rust クレート（`notchnux-core`, `notchnux-prefs`） |
| `ringo-panel-button` | スキーマ定義元（`org.ringo.shell.extensions.panel-button`）、Ringo エンブレム SVG 資産 |
| `ringo-workers-rs` | スキーマ定義元（`org.ringo.shell.extensions.circle-to-search`） |

## dconf 移行 (`ringo-apply-helper migrate`)

`apply-ringo-desktop` の初回実行時に `ringo-apply-helper migrate`（Rust）が一度だけ実行されます（完了マーカー: `~/.local/state/ringo/dconf-migration-v1.done`）。

- 移行前に `dconf dump /` を `~/.local/state/ringo/pre-ringo-dconf-backup-<日時>.ini`（権限 `600`）へ退避します。
- 旧 `/org/gnome/shell/extensions/*` の設定値を新 `/org/ringo/shell/extensions/*` へコピーし（既存キーは上書きしない）、テーマ・カーソル・サウンド・Files(RS) 関連付け・管理済み旧テーマディレクトリを整理します。
- 2 回目以降のログインではマーカーを見て即終了する冪等設計です。

## 検証スイート (`ringo-verify` & `checks.ringo-contracts`)

Ringo デスクトップのビルド時・ランタイム・検証スクリプト群はすべて Rust で構成されています（`desktop/ringo/` 配下の Python コード 0 件）。

- `checks.ringo-contracts`（[`pkgs/lib/checks.nix`](../../../pkgs/lib/checks.nix)）: `desktop/ringo/` 配下の Python 0 件確認、旧識別子ゼロ確認、`tokens.json` と `palette.js` の一致確認、`frozen-assets.json` 検証、`ringo-build-tool audit-core` 実行。
- `ringo-build-tool symbolize`（`desktop/ringo/shell/ringo-tools-rs/src/symbolize.rs`）: `*-dark.svg` トレイアイコンの塗り専用 `*-symbolic.svg` 変換および描画比較（`resvg::usvg` + `tiny_skia::Path::stroke` + 2D 平面ブーリアン演算）。
- `ringo-verify`（`desktop/ringo/shell/ringo-tools-rs/src/verify/`）: `gtk-palette`, `appearance-apply`, `accent-runtime`, `accent-assets`, `gtk-source-compat`, `normalize-app-icons`, `gtk4-settings-ini`, `dock-panel-runtime`。
- GTK C プローブ（`desktop/ringo/ui/tests/`）: `gtk3_css_probe.c`, `gtk4_settings_probe.c`（既存の `test_fcitx_theme.cpp` と同方式）。

## 純 Rust コンポジタ (`ringo-shell`)・純 systemd セッション・`tuigreet`

ユーザーセッションは Mutter / Clutter / GJS / `gnome-session` に依存しない純 Rust（Smithay 0.7 + GTK4 layer-shell）構成です。

- **実装**: `desktop/ringo/shell/ringo-shell-rs/`（ワークスペース: `ringo-ipc`, `ringo-comp` → `ringo-shell`, `ringo-ui` → `ringo-shell-ui`）
- **パッケージ**: `pkgs/ringo-shell-rs.nix`（`pkgs.localPackages.ringo-shell-rs`、`bin/ringo-session`・`lib/systemd/user/org.ringo.Shell@user.service`・`lib/systemd/user/ringo-session.target`・`share/wayland-sessions/ringo.desktop` を同梱、`passthru.providedSessions = [ "ringo" ]`）
- **セッション配線**: `ringo-session` が環境変数を systemd / D-Bus へ伝搬し、`org.ringo.Shell@user.service`（`ringo-shell --mode=user`、`ManagedOOMPreference=avoid` / `MALLOC_ARENA_MAX=2`）と `ringo-session.target` を直接起動します（`gnome-session` 非依存）。`ringo-shell` は GPU 壁紙共有キャッシュ（`GpuWallpaperCache` + `malloc_trim(0)`）、GUI アプリの `app.slice` スコープ分離、およびネイティブ `org.freedesktop.impl.portal.Background`（`ringo.portal`）を内蔵し、`ringo-shell-ui`（トップバー / Notch / グローバルメニュー / トレイ / Dock / コントロールセンター / 通知センター + バナー + アプリ別 `notifications_policy` / OSD / モーダル）を `UiSupervisor` で監視・自動再起動します。
- **ログイン画面 (`greetd` + `tuigreet`)・Plymouth・`fastfetch` 同期**: GDM を廃止し、`desktop/ringo/core/modules/tuigreet.nix` による macOS 風ダーク TUI ログイン画面を採用しています。かじられていない 20×20 Ringo エンブレム（`desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt`）を単一ソースとし、`ringo-tuigreet-theme-sync` が設定中のアクセントカラー（固定 9 色 / Matugen / 手動パレット）から調和した 5 色アクセント＋スペキュラーハイライト 5 色を含む WCAG コントラスト確認済み 16 色 VT パレットを `/var/lib/ringo-tuigreet/palette.txt` へ同期すると同時に、`fastfetch` ロゴ（`/var/lib/ringo-tuigreet/fastfetch-logo.txt`）と Plymouth 起動画面ロゴも自動同期します（`accent.json` / `matugen-palette.json` を `systemd.paths` で監視）。`ringo-session-wrapper` が `XDG_SESSION_TYPE=wayland` / `XDG_CURRENT_DESKTOP=Ringo` / `XDG_SESSION_DESKTOP=ringo` を設定して `ringo-shell-rs/bin/ringo-session` を直接起動します（Linux VT 上では `ter-u24n` / `jp106` / `C.UTF-8`、ユーザーセッションは `/etc/profile` と `90-ringo-locale.conf` 経由で `ja_JP.UTF-8`）。
