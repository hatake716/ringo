# DESKTOP-FILES.md — デスクトップのアイコンとファイル (DING Rust + GTK4 版)

デスクトップにアイコンを出すのは **`desktop-icons@ringo.local`** の Rust + GTK4 再実装
(`apps/ding-rs`)。`desktop/ringo/ui/extensions.nix` の `desktopIcons` として有効にしており、
GNOME Shell 側の薄い ESM ブリッジ + FFI typelib (`ding-shell` → `DingRs-1.0.typelib` / `extension.js` / `prefs.js`) と、
ネイティブ GTK4 / libadwaita デーモン (`ding-daemon`, `org.ringo.DesktopIcons`) で構成される。

## 1. 背景メニュー (デスクトップを右クリック)

デスクトップの右クリックメニューには次を出している (`crates/ding-daemon/src/app.rs`)。

- **新しいフォルダを作成** … 連番回避付きの新規フォルダ作成。
- **新しいテキストファイルを作成** … 排他的に空の `.txt` を 1 つ作る (下記 3 参照)。
- **貼り付け / 元に戻す / やり直し / すべて選択 / アイコンを整列 / 並べ替え** … 通常のファイル操作・整列メニュー。
- **ウィジェットを編集…** … Shell 拡張側の DBus アクション `editWidgets` を呼び、`macos-desktop` 拡張のウィジェット編集モードに入る。
- **ファイルで表示 / ターミナルで開く** … Desktop フォルダをファイルマネージャー / 端末で開く。
- **背景を変更… / ディスプレイの設定 / デスクトップアイコンの設定** … カスタム設定アプリや DING の GTK4/Adw 設定画面を開く (下記 8 参照)。

## 2. 既定値 (dconf)

`desktop/ringo/ui/dconf-defaults.nix` に **既定値としてだけ** 置く。設定アプリや
`gsettings` で選び直せばその値が残り、ログインで戻されない。

| キー | 既定値 | 意味 |
| --- | --- | --- |
| `start-corner` | `top-right` | macOS のように右端の列を上から下へ積み、埋まったら 1 列左へ移す |
| `keep-arranged` | `true` | 並べ順を保つ |
| `arrangeorder` | `NAME` | 名前で並べる |
| `show-home` | `false` | ホームのアイコンは出さない |
| `show-trash` | `false` | ゴミ箱も出さない |
| `add-volumes-opposite` | `false` | 外付けドライブを逆端に寄せず同じ角から積む |

スキーマは `apps/ding-rs/assets/schemas/org.ringo.shell.extensions.desktop-icons.gschema.xml`
(コンパイル先は拡張ディレクトリの `schemas/gschemas.compiled` およびシステム側の `share/glib-2.0/schemas/`)。
UUID は `desktop-icons@ringo.local`。

## 3. 「新しいテキストファイルを作成」の安全な作り方

`apps/ding-rs/crates/ding-core/src/text_file.rs` と `desktop_dir.rs` が担当する。

- 書き先は **実在する XDG Desktop** (`GLib::user_special_dir(Desktop)`)。
  未設定 (`None`) や HOME そのもののときは、HOME 直下に書きにいくのを避けるため
  **作らずにエラー** にする (通知で知らせる)。
- 空の `.txt` を **排他的に作る** (`std::fs::OpenOptions::new().write(true).create_new(true)` = `O_CREAT|O_EXCL`)。
  同名のファイルが既にあれば壊さず `新しいテキストファイル 1.txt`、`2.txt` … と連番で避ける。
  **壊れた/有効なシンボリックリンクも辿らない** (`O_EXCL` は既存リンクでも `EEXIST` を返す)。
  モニターが更新される前に連打しても、既存のものを上書き・切り詰めはしない。
- シェルは起動しない。失敗時は DBus 通知 (`org.freedesktop.Notifications`) で知らせる。

Desktop ディレクトリ自体がまだ無いときは、列挙前に安全検証のうえ自動作成する (`ensure_desktop_dir_at`)。

## 4. XDG Desktop ディレクトリについて

書き先は `~/.config/user-dirs.dirs` の `XDG_DESKTOP_DIR` が指す場所。これは
XDG user-dirs 規格そのもので、`GLib.get_user_special_dir(DIRECTORY_DESKTOP)` や
`xdg-user-dir DESKTOP` が同じ値を返す。このリポジトリ (NixOS) には
`XDG_DESKTOP_DIR` を直接決める NixOS オプションは無い (Home Manager の
`xdg.userDirs` はこの構成では使わない)。実際の値は `user-dirs.dirs` が決める。

この機体の `user-dirs.dirs` は Desktop を日本語の `デスクトップ`
(`~/デスクトップ`) にしている。`XDG_DESKTOP_DIR` が未設定 (空) のときは
上記 3 のとおり作成を中止するので、その場合は `user-dirs.dirs` に
`XDG_DESKTOP_DIR` を定義する。

## 5. 個人設定の残し方と反映

- 上記の表の値は **既定値**。切り替えた値は利用者の dconf データベースに残る。
- 見た目の問題で反映が怪しいときは、一度 **ログアウト → ログイン** で DING が
  作り直される。拡張や `ding-daemon` を変えたときは `nixos-rebuild switch` 後に
  同様にログアウト / ログインする (この構成では Shell の再起動を強制しない)。
- 設定の書き換えは「デスクトップアイコンの設定」(libadwaita ネイティブ画面) か
  `gsettings` を使う。

## 6. ビルド時の検査

- `cargo test --workspace` (`RUSTFLAGS="-D warnings"`) で `ding-core` の排他的 `.txt` 作成・同名/壊れたリンク回避・右上角レイアウト・ウィンドウ指令パーサ・`ding-shell` FFI ラウンドトリップを検証する。
- `pkgs/gnome-shell-extension-desktop-icons-ng.nix` の `installCheckPhase` で以下を実行し、失敗したらビルドを落とす:
  - `ding-daemon --self-check` (Light/Dark CSS パース検証 + 一時ディレクトリでの `.txt` 排他的作成・リンク衝突チェック)
  - `xvfb-run` + `dbus-run-session` 配下での `ding-daemon --smoke-test` (GTK4 ウィンドウ / メニュー / 選択状態生成のスモークテスト)
  - `gjs-console` による `DingRs-1.0.typelib` のロードと FFI 呼び出し確認

## 7. デスクトップ表面の透過 (GTK4 CSS)

`ding-daemon` は全モニタサイズの GTK4 `GtkApplicationWindow` (タイトル `Desktop Icons <N>`、CSS クラス `desktopwindow`) を描画し、
その裏に Shell が壁紙をコンポジットする。Shell 側の `ding-shell` (`libmutter` 連携) は
ウィンドウを最背面 (`keepAtBottom` / `META_WINDOW_DESKTOP`) に固定し、ウィンドウ一覧やワークスペース切替から隠す。
`crates/ding-daemon/src/style.rs` が優先度 `USER + 1` (801) で `window.desktopwindow` /
`window.desktopwindow:backdrop` を完全透過にし、グローバルの `~/.config/gtk-4.0/gtk.css` が壁紙を隠さないようにする。
`desktop/ringo/themes/gtk3-macos.css` 側にも互換ルールを残している。

## 8. 「背景を変更…」「ディスプレイの設定」の起動先

カスタム設定アプリ `nixos-system-settings` (環境変数 `SYSTEM_SETTINGS_BIN` で絶対パスを埋め込み) へ直接接続する。

- **背景を変更…** … `nixos-system-settings --panel appearance` (Appearance パネル)。
- **ディスプレイの設定** … `nixos-system-settings --panel display` (DisplaysPage「画面」、単数形 `display` に注意)。

どちらもシェルを経由せず `Gio::AppInfo::create_from_commandline` 相当で直接起動する。

## 9. コンテキストメニューの Liquid Glass (GTK4 `PopoverMenu`)

背景・ファイル・並べ替えのサブメニューは、`ding-daemon` が作る GTK4 の `GtkPopoverMenu`
(CSS クラス `desktopmenu`)。見た目は 2 層で構成する。

- **CSS (`crates/ding-daemon/src/style.rs` の優先度 `USER + 1`)** — `popover.desktopmenu > contents` を角丸 16px、半透明の `@liquid_floating` 面・ハイライト・ローライン・影で描画し、既存の `gtk4-macos.css` と同じ Liquid Glass パレット (@define-color が無い環境向けのフォールバック定義付き) に揃える。
- **Shell 側 (`macos-desktop` 拡張の `lib/desktop-window.js` / `lib/desktop-menu-glass.js`)** — `ding-daemon` の `gtk_application_id` (`org.ringo.DesktopIcons`) と初期タイトル `Desktop Icons <N>` を識別し、ポップアップメニューの背面に壁紙ぼかしを添える連携を維持する。

**反映:** `ding-daemon` や `extension.js` / `DingRs-1.0.typelib` を更新した際は、`nixos-rebuild switch` 後に **ログアウト → ログイン** してセッションを再読込する。
