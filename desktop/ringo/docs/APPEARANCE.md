# 外観 (ライト / ダーク / 自動) — macOS 27 に合わせた切り替えの仕組み

2026-09-27 に、それまでダーク固定だったデスクトップへライトモードを足した。
macOS 27 のシステム設定 > 外観 と同じく「ライト」「ダーク」「自動」を選べ、
OS 全体 (Shell・GTK3・GTK4/libadwaita・自作アプリ・Qt・入力メソッド・
メニューバーの記号) が同時に切り替わる。この文書は仕組みの約束事と色の
表をまとめたもので、実装はここに書いた名前と値に合わせる。

## Pulsar OS の UI（Bitten Fruit、2026-11-28）

公式の [GNOME セッション設定](https://github.com/Inled-Pulsar-OS/PKG/blob/8d89a6e2eec34d415bc34b044cc6ef4c7ef2f8eb/pulsaros-gnome/etc/dconf/db/local.d/00-pulsaros-theme) を基準にしている。Pulsar のソースの版とハッシュは `desktop/ringo/ui/pulsar-*.nix` にある。

| 画面・操作 | この PC での使い方 |
|---|---|
| Dock、Liquid Glass、Mission Control | Pulsar Dock が各画面のアプリとウィンドウプレビューを表示する。GooglebookOS・Looking Glass は使用中のモニターだけ Dock を隠す。既存の Genie アニメーション、Spaces、デスクトップウィジェットも利用できる。 |
| コントロールセンター、通知、ノッチ | 右上のコントロールセンターには、従来のクイック設定、外観の切り替え、音量、再生中のメディアを表示する。右上の日付から通知履歴、カレンダー、予定、世界時計、天気、ショートカットを開く。画面上部のノッチにはメディアと一時的なファイル置き場があり、背景の透明度は Liquid Glass の設定に連動する。ノッチの予報はデスクトップの天気ウィジェットと同じ都市を使う。 ファイルをノッチにドロップし、シェルフの「AirDrop で送信」または「AirDrop ですべて送信」から AirDrop アプリで宛先を選べる。 |
| アプリのメニューバー | Pulsar がベースにした Orbit を用い、対応アプリの D-Bus メニューまたはアプリ別ショートカットを表示する。Nix-Spotlight は Super + Space、Mission Control は Super 単押しで開く。画面ロックは GNOME が担当する。 |
| ファイル | アプリからフォルダー、ごみ箱、ダウンロード済みファイルの場所や情報を開くと Files(RS) に表示する。XDG Desktop Portal 経由のファイル選択・保存ダイアログ (`org.freedesktop.impl.portal.FileChooser`) も Files(RS) (`files-rs.portal`) で開く。上部の日本語メニューから表示や移動を選べ、スペースキーで Quick Look を開ける。マウント済みのリモートフォルダーも Files(RS) で表示する。未マウントの仮想場所や外部ボリュームを含むごみ箱の統合表示には GVfs・Nautilus を使う。 |
| スクリーンショット | GNOME のスクリーンショット画面で日本語・英語の文字認識、QR コード読み取り、Google レンズを選べる。レンズを押すと、選択範囲をブラウザー経由で Google に送る。 |
| GTK、アイコン、壁紙 | ライト・ダークの Shell と GTK の素材に MacTahoe を使う。既存プロファイルの `WhiteSur-…-macOS` という名前、独自のアクセント色のフォルダー、Qt の Kvantum 設定を引き継ぐ。アイコンは MacTahoe を優先し、壁紙の一覧には Ringo Tahoe と昼夜連動の MacTahoe が加わる。 |
| 起動・ログイン | 起動中は従来の `ringo` テーマで、黒い背景に白い NixOS ロゴと進捗バーを表示する。GDM はデスクトップの壁紙と MacTahoe を使う。 |
| 配布版に固有の画面 | GRUB・rEFInd のテーマと Calamares のインストール画面はそれぞれのローダーやインストーラーに結び付いている。この PC の起動選択は systemd-boot、認証は GDM/PAM、ソフトウェア管理は既存の App Store と NixOS が担当する。 |

## 1. 何が「今の外観」を決めるか

唯一の元は `org.gnome.desktop.interface color-scheme`。

| 値 | 意味 |
|---|---|
| `prefer-dark` | ダーク |
| `prefer-light` | ライト |
| `default` | ライト (GNOME の既定値。上流の Quick Settings の「ダークスタイル」を切ると書かれる。ロック画面のクイック設定の切り替えはこれ。この構成のコントロールセンターの「ライト」は `prefer-light` を書く) |

`default` をライトとして扱うのは、libadwaita・ポータル・fcitx5・壁紙
(background.js) がもともとそう読むため。GNOME Shell だけが `default` を
ダークと読んでいた (js/ui/sessionMode.js の `'restrictive'` が
`colorScheme: 'prefer-dark'` を持ち、`'user'` がそれを受け継ぐ)。
gnome-shell の overlay で `'user'` モードに `colorScheme: 'prefer-light'` を
足し、`Main.getStyleVariant()` が `prefer-dark` のときだけ `'dark'` を返す
ようにした。ログイン画面 (`'gdm'`) と `'unlock-dialog'` は触らず、
`'restrictive'` の `prefer-dark` を受け継いだまま。このため `default` は、
ロック画面の上ではダーク、ロックを解くとライトに見える (7 章の「ロック画面」)。

- Shell 内の判定: `Main.getStyleVariant()` (`'light'` / `'dark'`)。
  変化の知らせは `St.Settings.get()` の `notify::color-scheme`。
- GTK4 / libadwaita: CSS の `@media (prefers-color-scheme: dark)`。
- それ以外 (GTK3・アイコン・Qt・fcitx5 の候補窓): 外観モジュールと補助
  スクリプトが名前を差し替える (下の 3・4)。

## 2. 「自動」

macOS の「自動」は日の出・日の入りで切り替わる。GNOME 50 には無いので
macos-desktop 拡張が持つ。

- 設定キー: `org.ringo.shell.extensions.desktop` の `appearance-auto`
  (b, 既定 false)。
- 設定アプリの「自動」はこのキーを true にする (color-scheme には
  `default` を書かない)。「ライト」「ダーク」はキーを false にしてから
  color-scheme を書く (pkgs/patches/system-settings-light.patch)。
- 日の出・日の入り: NOAA の式 (lib/sun.js)。座標は `time.timeZone` の
  代表地点 (/etc/zoneinfo/zone1970.tab。Asia/Tokyo なら 35.65N 139.74E)。
  読めなければ 7:00 / 19:00 固定。
- 書くのは境目 (日の出・日の入り)、拡張の有効化時 (ログイン・ロック
  解除)、スリープからの復帰時 (login1 の PrepareForSleep)、
  `appearance-auto` が true になった時だけ。境目のタイマーは長くても
  1 時間で見直す (壁時計が飛んでも 1 時間以内に正しい側へ戻る)。見直して
  今の外観が予定どおりなら何も書かない。
- 自動のまま利用者がコントロールセンターの「ライト」か「ダーク」を押すと、
  `appearance-auto` は false になる (設定アプリかコントロールセンターで
  「自動」を選び直すまで手動のまま)。コントロールセンターは color-scheme
  より先にキーを降ろす。今と同じ外観を押したときは、キーだけ降ろして
  その外観に留まる (color-scheme が `default` のときの「ライト」だけは
  `prefer-light` へ直すが、見た目は同じなので溶かさない)。溶かすのは見た目が
  変わるときだけで、キーを降ろすより前に今の画面を撮る。コントロール
  センターの「自動」は設定アプリの「自動」と同じく、キーを true にするだけ。
  ほかの経路 (GNOME の設定・`gsettings`) で外観が予定と逆になったときも、
  `lib/appearance.js` が手で選んだものとみなして同じくキーを降ろす。
- ロック中は macos-desktop が止まっているので、ロック画面のクイック設定の
  「ダークスタイル」(上流のまま) で外観を変えても、その場ではキーは降りない。
  `lib/appearance.js` は最後に見た color-scheme と自分が書いた値をモジュールの
  外に持っており、ロックを解いた有効化で、予定で書くより先に前と比べる。
  予定と逆の外観になっていれば手で選んだものとしてキーを降ろすので、選んだ
  外観が残る。何も触らずに境目をまたいだロックなら、ロックを解いたときに
  予定の外観へ切り替わる。
- 手で選んだかどうかは外観 (ライト / ダーク) で比べ、文字列では比べない。
  `prefer-light` と `default` の行き来 (ロック画面で入れてすぐ切ると
  `prefer-light` → `prefer-dark` → `default`) は選び直しに数えない。自分が
  書いた値と、予定と同じ側への変化も数えない (`lib/appearance-choice.js`。
  ビルド中に `tests/test-appearance-choice.js` が確かめる)。

## 3. 切り替えの担当

| 面 | 担当 | 方法 |
|---|---|---|
| Shell のテーマ | macos-desktop `lib/appearance.js` | `Main.setThemeStylesheet(<datadir>/themes/WhiteSur-{Light,Dark}-macOS/gnome-shell/gnome-shell.css)` + `Main.loadTheme()`。user-theme 拡張は使わない |
| Shell の既定シート (ロック画面の下地) | gnome-shell 本体 | overlay で `_widgets.scss` に足した層が `$variant` で分かれる |
| Liquid Glass・Dock・角丸の縁と影・コントロールセンター・通知センター | macos-desktop の各モジュール | `notify::color-scheme` で作り直す |
| メニューバーの記号の色 | macos-desktop `lib/menu-bar.js` | 壁紙とバーの地の明るさから決め、`#panel` に `macos-panel-dark` を付け外し |
| 他の拡張の CSS | 各拡張 | `stylesheet-light.css` / `stylesheet-dark.css` (Shell 50 が自動で読み替える。両方要る)。共通の寸法は `stylesheet.css` に置き、パッケージがビルドで連結する。St の `@import` で読ませると取り込んだ規則が拡張の優先度を失い、テーマに負ける (pkgs/gnome-shell-extension-android-continuity.nix)。Liquid Glass の生成した stylesheet と同じ要素の同じ属性を同じ詳細度で書かない (St は同じ詳細度なら先に読んだ sheet を勝たせ、読む順は外観の切り替えで入れ替わる。macos-desktop のビルドで tests/test-sibling-stylesheets.js が止める) |
| トレイの記号 | St | `desktop/themes/tray-icons` の `<名前>-dark.svg` をビルドで塗りだけの `*-symbolic.svg` にし、`#panel` の文字色 (注意の点は `warning-color`) で塗らせる。St が塗り直すのは rect・path・ellipse・circle・polygon の fill だけ。外観でも記号の色でも変えない色が要る記号は、形を clipPath にして `<line>` の stroke で塗る。このため `#panel` に success-color・error-color は要らない |
| GTK3 | `lib/appearance.js` | `gtk-theme` を `Ringo-Light` / `Ringo-Dark` へ。規則は `~/.config/gtk-3.0/gtk.css` (USER 優先度) にあり、色は `@liquid_*` の名前だけで書く。名前の値は各テーマの `gtk-3.0/gtk.css` が持つ (desktop/ringo/ui/gtk-palette.py がビルドで分ける)。Flatpak にも見せるため、`apply-ringo-desktop` がテーマを `~/.local/share/themes` へ写し、全体の上書き設定 `xdg-data/themes:ro` で各アプリの `$XDG_DATA_HOME/themes` に重ねる (flatpak 1.16.6 `common/flatpak-context.c:3346-3378`)。テーマが名前を持たないとき (ハイコントラスト・`GTK_THEME`・Tweaks・古いバックアップ) のために、GTK3 のキーテーマ `~/.themes/Default`・`Emacs` に「代わりのパレット」(名前をそのテーマの標準の色へ当てる) を入れ、`~/.themes:ro` で Flatpak にも見せる。キーテーマは優先度が最も低く、WhiteSur-*-macOS が名前を持つときは使われない。`gtk-key-theme` が空の文字列だとキーテーマを読まないので、ログインで空なら既定の `Default` に戻す |
| アイコン | `lib/appearance.js` | `icon-theme` を `Ringo-Icons-Light` / `Ringo-Icons-Dark` へ |
| GTK4 / libadwaita | GTK | `~/.config/gtk-4.0/gtk.css` の `@media`。ポータルから外観を受け取れない素の GTK 4 アプリ (X11 など) のために、補助スクリプトがホストの `settings.ini` に `gtk-interface-color-scheme` を書く (下の行) |
| 自作アプリ | 各アプリ | FORCE_DARK をやめ、自前の GtkCssProvider を `gtk-interface-color-scheme` に束ねて `@media`。Spotlight・AirDrop・このコンピュータについては、面の濃さも `glass-tint` から作る 2 つ目の provider で Liquid Glass のスライダーに従う (5 章) |
| Qt (Kvantum / qt5ct / qt6ct)・fcitx5 の候補窓・kdeglobals・GTK3/GTK4 の settings.ini | 補助スクリプト `ringo-appearance-apply light\|dark` | ファイルのキーを書き換える。`lib/appearance.js` が切り替えのたびに、`apply-ringo-desktop` がログインのたびに呼ぶ。ホストの GTK 4 の `settings.ini` にだけ `gtk-interface-color-scheme=light` / `dark` も書く。Flatpak のアプリにも届く: グローバルの上書き `xdg-config/gtk-4.0:ro` により、サンドボックスの中ではホストの `~/.config/gtk-4.0` が私有の `~/.var/app/<ID>/config/gtk-4.0` の上に重なる (flatpak 1.16.6 `common/flatpak-context.c:3346-3377`)。入っている GTK 4 のランタイムは 4.20.4 と 4.22.5 でこのキーを知っており、Wayland ではポータルの値が勝つので害は無い。4.20 より前のランタイムが入ると、そのアプリは起動のたびに `Unknown key` を出す (ホストだけに書いても避けられない)。起動中の Qt アプリは CopyQ (`copyq.service` を起こし直す) を除いて、起動し直すまで前の外観のまま |
| Kdenlive | 補助スクリプト `ringo-appearance-apply`・`apply-ringo-desktop` | Kdenlive は kdeglobals ではなく自分の設定 (Flatpak では `~/.var/app/org.kde.kdenlive/config/kdenlive-flatpakrc`) の `[UiSettings]` の配色で描く。入っている 26.08 は KF6 の KColorSchemeManager に任せていて `ColorScheme` (配色の ID) だけを読み書きし (メニューの「既定」はキーを消し、そのときは kdeglobals の配色になる)、26.04 は `ColorSchemePath` (ファイル名) だった。BreezeDark のままだとライトでは Kvantum の明るい部品と暗い一覧・白い記号が混ざるので、補助スクリプトが外観に合わせて両方のキーに `RingoLight` / `RingoDark` (`desktop/themes/kde-colors`) を書き、書いた値を印 `MacOSAppearanceColorSchemePath` に残す。書き換えるのは、印が無ければ 2 つのキーが無い・空・初めての起動の既定 (BreezeDark)・この 2 つのときだけ、印があれば `ColorScheme` が印のまま (`ColorSchemePath` は印のままか無い) のときだけ。変わっていれば Kdenlive の「設定 > カラーテーマ」で選んだもの (「既定」も) として、印を `chosen-in-kdenlive` に替えて以後は触らない。印は Kdenlive が初めての起動を終えてから (`[version]` の組がある) 付ける。26.08 は初めての起動のたびに歓迎画面が `ColorScheme=BreezeDark` を書くので (src/dialogs/splash.cpp)、初めての起動のあいだは BreezeDark で、次のログインか外観の切り替えで macOS の配色になる。配色ファイルは `apply-ringo-desktop` が `~/.local/share/color-schemes` へ置き、全体の上書き `xdg-data/color-schemes:ro` で Flatpak に見せる (無いうちは補助スクリプトが名前を書かない)。形は Kvantum (上の行)。窓枠を信号にするため、`apply-ringo-desktop` がアプリ個別の上書きに `sockets=!wayland;x11;` と `QT_QPA_PLATFORM=xcb` を足して XWayland で動かす (Wayland の Qt は窓枠を自分で描き、灰色の丸のボタンになる。X11 の窓枠は mutter-x11-frames が GTK 4 と `~/.config/gtk-4.0/gtk.css` で描く)。XWayland の枠なしの窓 (歓迎画面) は、角丸の効果が Chromium の影の余白と取り違えないよう、窓の持ち主のプロセスで見分ける (`lib/chromium-process.js`)。Wayland へ戻すには `flatpak override --user --socket=wayland --unset-env=QT_QPA_PLATFORM org.kde.kdenlive` (上書きに画面の項目があれば触らない)。起動中の Kdenlive は起こし直さない (次に開いたときから) |
| fcitx5 本体 (サーバー側の候補窓) | fcitx5 | `Theme=` は外観に合わせて `ringo-appearance-apply` が書く (ライト `ringo-glass-light` / ダーク `ringo-glass`)。`DarkTheme=ringo-glass` と `UseDarkTheme=True` は固定 (fcitx5 はポータルの color-scheme で自分で切り替える) |
| GNOME Console | Console | `theme` の既定を `auto` (システムの既定値としてだけ置く) |
| ログイン画面・起動画面 | — | ダークのまま (macOS のログイン窓も外観に関係しない) |
| ロック画面 | gnome-shell 本体 | どちらの外観でも、ぼかした壁紙の上に白い文字 (gdm-macos.css は外観で分けない)。ロック中は macos-desktop が止まり (metadata.json に session-modes が無く、既定の user だけで動く)、Shell の既定のシートだけで描く。ロック画面から開くクイック設定と画面キーボードは外観に従う (ただし `default` はここではダーク)。クイック設定の外観の切り替えは GNOME の「ダークスタイル」のまま (7 章) |

`gtk-theme`・`icon-theme`・`color-scheme`・`appearance-auto`・user-theme の
名前は、ログインのたびの `dconf load` (desktopSettings) に入れない。入れると
次のログインでダークや既定の値へ戻る。既定値としてはシステムの dconf
データベースにだけ置く (desktop/ringo/ui/dconf-defaults.nix。
desktop/ringo/default.nix の `defaultOnlySettings`)。入れるとビルドが落ちる
(desktop/ringo/ui/apply.nix の `OUTSIDE_SCHEMA`)。

appindicator の `custom-icons` は desktopSettings に残す。記号は
`*-symbolic.svg` で St が塗り直すので値は外観に依らず、実行中に書き換える
ものも無い (`lib/appearance.js` は書かない)。ストアの絶対パスを指すので、
ログインのたびの `dconf load` で今の世代のパスへ追随させる必要がある。

qt5ct/qt6ct の `icon_theme` と kdeglobals の配色は、ダークでは「ライトに
する前の状態」へ戻す (`ringo-appearance-apply` が
`$XDG_STATE_HOME/ringo-appearance-apply/before-light/` に写しを置き、ダークに
したときに写しへ戻して消す)。この機体のダークは契約の名前
(`RingoDark`・`Ringo-Icons-Dark`) と違う (kdeglobals は CosmicDark の配色、
ホストの qt5ct/qt6ct には `icon_theme` が無い) ので、ダークの見た目を変えない
ため。写しが無いままライトの名前が残っているときだけ、ダークの名前を書く。

## 4. 名前の約束

| もの | 名前 |
|---|---|
| Shell + GTK テーマ (ライト) | `Ringo-Light` (`gnome-shell/`、`gtk-3.0/`、`gtk-4.0/`) |
| Shell + GTK テーマ (ダーク) | `Ringo-Dark` (同上) |
| アイコン | ライト `Ringo-Icons-Light` / ダーク `Ringo-Icons-Dark` |
| Kvantum | ライト `RingoLight` / ダーク `RingoDark` |
| fcitx5 テーマ | ライト `ringo-glass-light` / ダーク `ringo-glass` |
| Kdenlive の配色 | ライト `RingoLight` / ダーク `RingoDark` |
| 補助スクリプト | `ringo-appearance-apply` (`light` か `dark` を 1 つ受け取る。引数なしなら今の color-scheme から決める) |
| 外観モジュール | `desktop/extensions/macos-desktop/lib/appearance.js` |
| メニューバーの記号 | `desktop/extensions/macos-desktop/lib/menu-bar.js`、`#panel` の class `macos-panel-dark` |
| 日の出・日の入りの式 | `desktop/extensions/macos-desktop/lib/sun.js` (Shell に依存しない。tests/test-sun.js) |
| トレイの記号 | `macos-tray-<名前>-symbolic.svg` (元の絵は `desktop/themes/tray-icons/macos-tray-<名前>-dark.svg`。ビルドで作る。attention の点は `class="warning"`) |
| GTK 4 の外観の値 | `gtk-interface-color-scheme=light` / `dark` (GTK の列挙の nick。書くのはホストの `~/.config/gtk-4.0/settings.ini` だけで、Flatpak にはグローバルの上書き `xdg-config/gtk-4.0:ro` の bind mount で同じファイルが見える) |

### GTK2 の扱いについて

MacTahoe の配布アーカイブから GTK2 の `gtkrc` と画像、Metacity のウィンドウ装飾を収録する。アクセントの生成時には GTK2 の選択色も変更する。GTK3 と GTK4 はビルド時にスタイルとリソースを検証する。GTK2 の描画はアプリ側で利用できるテーマエンジンに依存する。

## 5. 色の表

値の出どころ: [HIG] Apple Human Interface Guidelines の色 (2025-06 改訂)、
[M12] macOS 12 の NSColor 実測、[EST] macOS 26/27 の画面からの見積り。
この機体では Shell の角丸の面と GTK の窓をぼかせないので (メモ
blur-my-shell-no-rounded-blur)、半透明の面は文字が読める下限を残して
透かす。ライトの浮いた面とカードの下限は、本文 (黒 0.85) が黒い窓や暗い
壁紙の上でも 4.5:1 を保ち、下の窓の文字が張り合わない値にしてある
(2026-10-04 に 0.80 / 0.74 から 0.62 / 0.56 へ下げた。下の「Shell の面」)。

### 文字と線

| 役割 | ライト | ダーク |
|---|---|---|
| 本文 (label) | `rgba(0, 0, 0, 0.85)` [M12] | `rgba(255, 255, 255, 0.92)` (従来値) |
| 補助 (secondaryLabel) | `rgba(0, 0, 0, 0.50)` [M12] | `rgba(255, 255, 255, 0.55)` |
| 薄い (tertiaryLabel・無効) | `rgba(0, 0, 0, 0.26)` [M12] | `rgba(255, 255, 255, 0.25)` |
| 区切り線 (separator) | `rgba(0, 0, 0, 0.10)` [M12] | `rgba(255, 255, 255, 0.10)` |
| 入力欄の地 | `rgba(0, 0, 0, 0.05)` + 縁 `rgba(0, 0, 0, 0.10)` [EST] | 従来値 |

### システムの色

以下の表は青を基調としたレガシーフォールバックの参照を示しています。実際のGTK4 libadwaitaコントロールは、選択されたネイティブアクセントカラーに従います。詳細については、下記の「アクセントカラー」セクションを参照してください。

| 役割 | ライト | ダーク |
|---|---|---|
| アクセント (systemBlue) | `#0088ff` [HIG] | `#0a84ff` (従来値) |
| リンクの文字 | `#0068da` [EST] | `#419cff` |
| 赤 (破壊的) | `#ff383c` [HIG] | `#ff4245` |
| 橙 (注意) | `#ff8d28` [HIG] | `#ff9230` |
| 黄 | `#ffcc00` [HIG] | `#ffd600` |
| 緑 | `#34c759` [HIG] | `#30d158` |
| 選択行 (鍵窓) | `rgb(0, 99, 225)` [M12] | 従来値 |
| 選択行 (背後の窓) | `#dcdcdc` [M12] | 従来値 |
| フォーカスの輪 (入力欄) | `rgba(0, 103, 244, 0.50)` 3px [M12] | 従来値 |
| 信号 (閉じる・しまう・拡大) | 色は同じ。背後の窓の灰 `#cdcdcd` + 縁 `rgba(0, 0, 0, 0.12)` [EST] | 従来値 |

フォーカスの輪の 3px は入力欄 (GTK の entry・検索欄・spin button・dropdown) の
もの。ボタンのキーボードフォーカスは libadwaita の既定 (アクセントの約半分・
2px) のままで、コントロールセンターの外観の 3 択の輪もこれに合わせる (7 章)。

### 窓 (GTK)

| 役割 | ライト | ダーク |
|---|---|---|
| 窓の地 (chrome) | `#f5f5f7` [EST] | 従来値 |
| 内容の地 (view) | `#ffffff` [M12] | 従来値 |
| サイドバー | `rgba(242, 242, 246, 0.92)` [EST] | 従来値 |
| ヘッダーバーのボタンのカプセル | `rgba(255, 255, 255, 0.78)` + 縁 `rgba(0, 0, 0, 0.08)` + 影 `0 1px 3px rgba(0, 0, 0, 0.10)` [EST] | 従来値 |
| カード・グループ | `rgba(0, 0, 0, 0.035)` + 縁 `rgba(0, 0, 0, 0.06)` [EST] | 従来値 |
| ポップオーバー・ダイアログ | `rgba(250, 250, 252, 0.96)` + 縁 `rgba(0, 0, 0, 0.12)` + 影 `0 8px 24px rgba(0, 0, 0, 0.16)` [EST] | 従来値 |
| スイッチ (切) | `rgba(120, 120, 128, 0.20)` [HIG] | 従来値 |
| スクロールバーのつまみ | `rgba(0, 0, 0, 0.40)` / 触れると `0.55` [EST] | 従来値 |

GTK3 の影は、ライトでもダークと同じ形のまま (メニュー・ポップオーバー・
ダイアログ `0 18px 46px`、ボタン `0 2px 7px`) で、色と濃さだけが上の表に
従う。GTK 3.24 には `@media` が無く、テーマの層に書いた規則は
`~/.config/gtk-3.0/gtk.css` (USER 優先度) に負けるため。

### Shell の面 (Liquid Glass)

「設定 → 外観 → Liquid Glass」と Pulsar UI は、同じ「色合いの強さ」を読み書きする。
「設定 → 外観」のつまみを動かすと、Dock、コントロールセンター、通知など 11 の面に反映される。
面ごとの値が異なるときは Dock の値を表示し、つまみを動かすまで個別値を保つ。
コントロールセンターだけを変えるには、Pulsar UI の「詳細」で「クイック設定」を選ぶ。

下の表の t は、この PC の Shell 拡張が共通に使う Dock の濃さ
（`dock-tint-strength`、0.0〜1.0）。拡張はこの値を自作アプリ向けの `glass-tint` にも写す。
コントロールセンターの背景には専用の `quick-settings-tint-strength` を使い、
文字やアイコンの不透明度は保つ。[Shell の設定連携](extensions/macos-desktop/lib/liquid-glass.js)・[描画の実装](extensions/macos-desktop/lib/glass.js)

以下は Pulsar 導入前の Shell テーマで決めた配色の根拠である。
2026-10-04 に、ライトの浮いた面・カード・区画の白の透明の端を下げた。それまでは
透明の端でも 0.80 / 0.74 (コントロールセンターは区画の白 0.40 を重ねて実効 0.88)
あり、スライダーを動かして目に見えて変わるのはメニューバーだけだった。色付きの端
(t = 1) の値は変えていない。下限は、この機体の壁紙・標準の壁紙・白黒の窓・暗い
コードの上で合成した色のコントラスト比を計算して決めた (本文 4.5:1 を保つ 0.51、
下の窓の文字が張り合い始める 0.55)。`tests/test-glass.js` が、透明の端の本文の
比 (黒い窓の上で 4.5:1。白い窓の上は地によらず 14:1 を越える)、浮いた面とカードが
0.55 以上、ライトの透明と色付きの差 (0.3 以上)、ライトのコントロールセンターの実効 (0.75 以下)
を確かめる。コントロールセンターの中で開くメニュー (Wi-Fi・出力先など。
`.quick-toggle-menu`) は、下のトグルの上に重なって開くので不透明のまま
(WhiteSur の値)。

WhiteSur-Light が不透明な灰色で描く通知センターの部品 (カレンダー・予定・
世界時計・天気) の文字は、地が透けると灰色が地と一緒に暗くならず、透明の端の
黒い窓の上で 2.9:1 (#424242) まで下がった。ライトでは明るい地の上で同じに
見える黒の半透明へ描き直す (下の表の「通知センターの部品の文字」)。畳んだ
通知のまとまりは、下に重なったカードの中身を、まとまりの開き具合に合わせて
隠す (カードが半透明なので、下の文字が上の本文と重なって透けていた。
`lib/notification-center.js`)。

xnulinux の2枚の画像で、同じ壁紙の上に Dock の上端が4pxずれて写っている。
対応する帯を比較すると、Dock の内側2〜3pxで背景の明暗差が約6〜7割残る。
透明側の Dock を中性の灰色・不透明度34%として近似した。デスクトップが前面のときの
カレンダーと写真は白い面、天気は青い面にする。アプリにフォーカスが移ると、
`subdue-when-focused` が有効な場合は、この3枚の地に壁紙が透ける。
ポップアップの不透明度は、本文が明暗両方の背景で読める範囲に調整した。
ハイコントラスト時は Dock・カード・クイック設定・トレイメニューの地を不透明にする。
[デスクトップ表示](https://github.com/AFK-surf/xnulinux/blob/5b9600a48f2dae4258361503d3c0aa1cee524706/docs/images/desktop.jpg)・[アプリ表示](https://github.com/AFK-surf/xnulinux/blob/5b9600a48f2dae4258361503d3c0aa1cee524706/docs/images/macos-and-linux.jpg)

| 面 | ライト | ダーク |
|---|---|---|
| 地の色 (GLASS) | `rgb(246, 246, 248)` | `rgb(38, 41, 49)` |
| 浮いた面 (一般のメニュー・バナー・OSD・Space の切替表示) の不透明度 | `0.62 + 0.35t` | `0.62 + 0.35t` (Space の切替表示は地なし) |
| 通知センターのカードと、アプリが前面のカレンダー・写真・天気 | `0.56 + 0.40t` | `0.70 + 0.22t` |
| Pulsar のコントロールセンターの背景 | 「クイック設定」の色合いの強さ（0.0〜1.0）。ハイコントラスト時は 1.0 | 同じ |
| アプリのトレイメニュー | `0.62 + 0.35t` | `0.70 + 0.27t` |
| コントロールセンターのタイルとスライダー | Pulsar のスタイルで区画の背景・枠・選択状態を指定。[コントロールセンターのスタイル](macos/pulsar-control-center.patch) | 同じ |
| 通知センターの部品の文字 (カレンダー・予定・世界時計・天気) | 本文 `rgba(0, 0, 0, 0.85)`・補助 `rgba(0, 0, 0, 0.65)` (WhiteSur の `#565656` の写し)・薄い `rgba(0, 0, 0, 0.42)` (前後の月・予定なし)・今日を選んだとき `#ffffff` | 通知本文と予定・時計・天気・月の見出しは白96% |
| 縁 | `rgba(0, 0, 0, 0.14 − 0.04t)` | `rgba(255, 255, 255, 0.30 − 0.12t)` |
| メニューバーの地 (BAR) | `rgb(246, 246, 248)` を `0.02 + 0.60t²` | `rgb(14, 16, 22)` を `0.02 + 0.50t²` |
| Dock の地 | `rgb(166, 158, 162)` から `rgb(246, 246, 248)`、不透明度 `0.34 + 0.56t` | 同じ灰色から `rgb(42, 45, 54)`、不透明度 `0.34 + 0.58t` |
| Dock の縁 | `rgba(0, 0, 0, 0.10)` | 上記の縁と同じ |
| Dock・通知カード・ウィジェット・クイック設定・トレイメニューの影 | 面の外側に黒80%、下4px、ぼかし8px。標準Shellでは黒15% | 同じ |
| Dock の起動中の点 / 区切り | `rgba(0, 0, 0, 0.55)` / `rgba(0, 0, 0, 0.16)` | `rgba(255, 255, 255, 0.82)` / `0.28` |
| Dock の名前の札 | 地 `rgba(246, 246, 248, 0.94)`・文字 `rgba(0, 0, 0, 0.85)`・縁 `rgba(0, 0, 0, 0.12)` | 従来値 |
| メニューの項目に触れたとき | `rgba(0, 0, 0, 0.07)` (文字は本文の色のまま) | `rgba(255, 255, 255, 0.12)` |
| トグル (切) の丸 | `rgba(0, 0, 0, 0.07)`、記号 `rgba(0, 0, 0, 0.80)` | 従来値 |
| トグル (入) の丸 | アクセント、記号は白 | 同じ |
| スライダー | 溝 `rgba(0, 0, 0, 0.10)`・量 `#ffffff` (縁 `rgba(0, 0, 0, 0.06)` は描かれない)・つまみ `#e5e5ea` [HIG systemGray5]・記号 `rgba(0, 0, 0, 0.55)` | 従来値 (つまみ `#ffffff`・量 `rgba(255, 255, 255, 0.92)`) |
| OSD の量 | 溝 `rgba(0, 0, 0, 0.12)`・量 `rgba(0, 0, 0, 0.78)` | 従来値 |
| 窓の縁 (角丸シェーダー) | `rgba(0, 0, 0, 0.10)` | `rgba(255, 255, 255, 0.20)` |
| 前面の窓の影 | ダークより薄く (不透明度 × 0.6) | 従来値 |
| Overview の上の面 (フォルダ・ウィンドウ名・Dash の名札) | ダークと同じ式 (外観で変えない。暗くした壁紙の上にあり、中の文字は WhiteSur-Light でも白) | 従来 |
| Space の切替表示 | 地は浮いた面と同じ式・縁は面の縁 (拡張が止まっているときはテーマの `rgba(246, 246, 248, 0.88)` + 縁 `rgba(0, 0, 0, 0.12)`)、点 `rgba(0, 0, 0, 0.50)` / 今の Space `rgba(0, 0, 0, 0.85)` | 上流のまま (白 0.5 / 白) |

スライダーの縁 (`-barlevel-border-*`・`-slider-handle-border-*`) は GNOME 50 では
描かれない。BarLevel と Slider (js/ui/barLevel.js・slider.js) は溝・量・つまみを
平らな色で塗るだけで、つまみは前景色の丸を量の端に重ねる。macOS のライトの
つまみは白に影で白い量から浮くが、影も描けないので、つまみも白だと量に溶けて
どの音量でも見えなかった (2026-09-29、インストーラーの VM と、実機の世代と
設定で動かしたヘッドレスの Shell で確かめた)。影の代わりにつまみを systemGray5 で塗る。ダークはつまみの白が量
(白 0.92) より明るいので見えており、変えていない。ビルド中に
`tests/test-glass.js` が両外観でつまみと量が別の色かを確かめる。

### 自作アプリのガラスの面 (Spotlight・AirDrop・このコンピュータについて)

2026-10-04 から、3 つのアプリの半透明の面も同じスライダーに従う。それまでは
各アプリの `style.css` の固定の濃さ (ライト 0.96 / 0.94 / 0.94、ダーク
0.94 / 0.82 / 0.86) で、スライダーを動かしても変わらなかった。固定値は
ライトのほうが濃いが、下の式では逆に、t < 1 ではダークの下限のほうが高い。

| 面 | ライト | ダーク |
|---|---|---|
| 不透明度 | `0.62 + 0.35t` (Shell の浮いた面と同じ) | `0.75 + 0.22t` |
| 地の色 | `rgb(246, 246, 248)` | Spotlight `rgb(32, 35, 43)`・AirDrop `rgb(26, 28, 36)`・このコンピュータについて `rgb(28, 30, 38)` (各アプリの従来の色) |

ダークの下限を Shell より上げたのは、暗い地は白い窓の上で明るくなり、白い字
との差がすぐ縮むため。0.62 では純白の字でも比が 4.5〜4.8 しか出ず、艶 (上辺の
白の重ね) と字の alpha を入れた本文は 3.3〜4.4 だった。0.75 で本文が 4.5:1 を
越え、下の窓の字の透けもライトの透明の端より弱くなる。色付きの端は Shell と
同じ 0.97。Shell のダークの浮いた面 (0.62 から) は文字が WhiteSur の灰色で、
透明の端を白い窓の上に置くと読みにくいのは従来から (上の「Shell の面」)。

仕組み: 各アプリの `glass.py` (3 つとも同じ中身) が、`style.css` の provider の
1 段上の優先度 (Spotlight 601、AirDrop・このコンピュータについて 802) に、面の
`background-color` だけを書いた provider を重ね、`glass-tint` が変わるたびに
作り直す。外観は `style.css` と同じく `@media` を `gtk-interface-color-scheme`
に束ねる。拡張のスキーマはシステムの既定の場所に無いので、ラッパー
(`pkgs/*.nix`) が拡張のパッケージの `schemas` を `RINGO_DESKTOP_SCHEMA_DIR` で
渡す。読めないとき (単体で動かしたときなど) は `style.css` の固定の濃さのまま
で、環境変数があるのに読めなければ stderr に 1 行出す。環境変数の名前を
書き損じると何も出ないので、ビルドがラッパーの中身を名前ごと確かめる。ビルド中に
`tests/test_glass.py` が、式、生成した CSS、拡張の `lib/glass.js` の式との
突き合わせ、本物のスキーマで値の変化に追従すること、透明の端の字の比
(ライトは黒い窓、ダークは白い窓の上で、本文 4.5:1・補助約 3:1) を確かめる。
透明の端でこれを割る字は色を上げた (各 `style.css` の注記)。

従わないもの: Spotlight の右クリックのメニューとアプリのポップオーバー
(`~/.config/gtk-4.0/gtk.css` の USER 優先度が塗る)、Spotlight の答えのカードの
白 (面の上に重なる)。

### メニューバーの記号

macOS 26 以降のメニューバーは透明で、記号の色は外観ではなく下の壁紙の
明るさで決まる。ここでも同じにする (`lib/menu-bar.js`)。

- 見る明るさ = 壁紙のメニューバーに当たる帯の平均輝度と、バーの地の色
  (上の BAR) をバーの不透明度で混ぜたもの。
- 0.60 を超えたら暗い記号 (`#panel.macos-panel-dark`)、それ以下なら白い記号。
- 暗い記号: 文字 `rgba(0, 0, 0, 0.85)`、影なし、触れたときの地
  `rgba(0, 0, 0, 0.08)`。白い記号: 従来どおり (ボタンの文字色は不透明な
  `#ffffff`。St は記号を文字色の alpha で薄めるので、ここを半透明にすると
  トレイの記号がすべて薄くなる)。
- トレイの注意の点 (`warning-color`): 暗い記号 `#ff8d28` / 白い記号 `#ff9f0a`。

## 6. 表からの例外

上の表は面と文字の既定。小さな文字の読みやすさなどの理由で、アプリが表と
違う値を使うところがある。値はそれぞれのファイルに理由と一緒に書いてある。

- **fcitx5 のライトの候補窓** (`desktop/themes/fcitx5-macos-light`): 選んだ
  候補は `#0088ff` の地に白い字で、GNOME のアクセントに従わない
  (`theme.conf` に `[AccentColorField]` を置かない)。ダークの `ringo-glass`
  は前からアクセントに従う (変えていない)。
- **AirDrop** (`apps/airdrop/style.css`): 注意の文字は `#763500` (表の橙
  `#ff8d28` は 11px の文字で 2.3:1)。2026-10-04 に `#b25000` からさらに
  落とした。不透明な色の字は面が透けても一緒に暗くならず、`#b25000` は
  透明の端の黒い窓の上で 1.7:1 だった (`#763500` で 3.1:1)。橙ではなく暗い
  茶色に見える。
- **このコンピュータについて** (`apps/about-this-computer/`): 表の値の補足
  (「8 コア・16 スレッド」) は Pango の `alpha="55%"` で、字の色の alpha を
  置き換える。ライトでは補足 (0.55) が値 (0.50) よりわずかに濃い。ダーク
  (値 0.64) と両方を 1 つの alpha で満たせず、補足は 92% の大きさでも区別
  しているので、そのままにしている (2026-10-04 に分かった。それ以前から)。
- **Android ミラーリング** (`apps/android-mirroring/style.css`): ライトの
  「問題あり」の記号は表の橙 `#ff8d28` (ダークは従来の黄 `#ffd60a`。黄
  `#ffcc00` は白地でほぼ見えない)。
- **ミュージック** (別リポジトリ cliamp-frontend の `DESIGN.md`): 文字の赤
  `#e0223b`、注意の文字 `#b35c00`。
- **Kdenlive** (`desktop/themes/kde-colors`): 値は表から取り、半透明の値は
  載る地に重ねた不透明な色にしてある (KDE の配色は不透明の色しか持てない)。
  違うのは次の 3 つ。
  - ダークの地は無彩色の灰 (窓 `#242424`・内容 `#1e1e1e`)。Shell と GTK の
    ダークの青みを持たせない (映像の色を判断する窓のため。macOS のダークと
    Final Cut Pro も無彩色)。窓の地は形を描く Kvantum の RingoDark の
    `window.color` と同じにして、継ぎ目を出さない。
  - タイムラインで選んだクリップの縁は黄 (Final Cut Pro と同じ)。Kdenlive は
    この縁に Complementary の組の Neutral (普段は橙) を使うので、その 1 つ
    だけを黄にしてある。
  - ダークのボタンの地 `#656565` の上の補助の文字は `rgb(200, 200, 200)`
    (表の 0.55 では 2.1:1)。
  - 背後の窓の選択行は表どおりの灰 (ライト `#dcdcdc`・ダーク `#464646`) だが、
    ライトの補助の文字は `rgb(100, 100, 100)` (表の 0.50 では灰の上で
    2.9:1)。KDE の配色は `ChangeSelectionColor=false` と
    `[Colors:Selection][Inactive]` で持つ (true だと KColorScheme 6.26 は
    窓の地を青で染めた色にする)。
- **Kvantum のライト (WhiteSur)**: 窓が非アクティブのとき、上流は文字を
  不透明度 45% にする行を 16 持っていた (普通の文字 9 つの部品・押し込まれた
  状態 7 つ。ボタン・ツールバー・メニューバー・タブ・チェックボックスなど。
  一覧もボタンから受け継ぐ)。別の窓を触っただけで Kdenlive の一覧もメニューも
  ほぼ読めなくなる (地 `#f5f5f5` の上で 157,157,157) ので、16 行とも消して
  アクティブのときと同じ色にした (desktop/ringo/ui/theme-assets.nix の
  kvantumWhiteSur。普通の文字だけを消すと、選んだタブだけが薄く残って無効に
  見える)。macOS も非アクティブの窓で文字の色を変えない。ダークの
  RingoDark (薄め方が軽い) は変えていない。Kvantum を使う Qt のアプリ
  すべてに効く。
- 表に行の無い値 (android-continuity の `stylesheet-light.css` の中間の
  濃さ、App Store の `app-store.css` の色の組) は、各ファイルが自分で決めて、
  理由を注記に書いてある。Spotlight・このコンピュータについて・AirDrop の面の
  不透明度は、2026-10-04 から 5 章の「自作アプリのガラスの面」の式に従う。

## 7. ライトモードを足したときにダークで変わったこと

ダークの見た目は変えない約束だが、次のものは意図して変えた (2026-09-27)。
外観をダークのまま使っていても、この変更を入れた後のログインから見える。

### メニューバー

- 記号の白と黒を、外観ではなく下の壁紙の明るさで決める (5 章の「メニュー
  バーの記号」。macOS 26/27 と同じ)。明るい壁紙の上では、ダークでも黒い記号
  (`#panel.macos-panel-dark`) になる。以前のダークは壁紙に依らず白。今の
  壁紙 (`picture-uri-dark`) はバーの下の帯の明るさが 0.36 ほどで閾値 0.60 より
  暗いので、白のまま (2026-09-27 の移行の検証で、`lib/menu-bar-luma.js` と
  同じ式で計算した)。
- 白い記号の注意の色 (`warning-color`) が St の既定の橙 (245, 121, 62) から
  5 の表の `#ff9f0a` へ。`class="warning"` を持つ記号 (トレイの注意の点、
  プリンターの警告、電池の残量低下など) の色が少し変わる。同じ規則は Shell の
  既定のシート (gnome-shell の overlay で足した層) にもあるので、ロック画面と
  ログイン画面 (GDM) のパネルの注意の記号も同じ色になる。
- トレイの記号の白が、絵の `#f5f5f7` から `#panel` のボタンの `#ffffff` へ。
  注意の点のまわりの縁取り (`#252529`) は透明になった。

### コントロールセンター

- 「ディスプレイ」の区画 (明るさのスライダーの下) に、設定アプリの「外観」と
  同じ「ライト」「ダーク」「自動」の 3 択を置いた (2026-09-28)。丸い記号の
  下に名前が並び (端末の区画の操作の列と同じ形)、選ばれているものの丸を
  アクセントで塗る。記号は設定アプリと同じ (☀・☾・◐)。以前は GNOME の
  「ダークスタイル」がほかのトグルと並んでいた。
  - 2026-09-27 のライトモードでは、「ダークスタイル」を「ディスプレイ」へ
    移して「ダークモード」と名付けた (macOS 27 の形)。切り替え 1 つでは
    「ライト」を選ぶ項目が無く、「自動」も選べなかったので (2026-09-28 の
    利用者の指摘)、3 択に替えた。GNOME の「ダークスタイル」は拡張が隠す
    (拡張が止まると見えるように戻る。ロック画面は下の「ロック画面」)。
- 書く値は設定アプリと同じ。「ライト」は `prefer-light`、「ダーク」は
  `prefer-dark` を (自動の途中なら先に自動を降ろしてから) 書き、見た目が
  変わるときだけ画面を溶かす。「自動」は `appearance-auto` を true にする
  だけで、予定の外観は `lib/appearance.js` が書く (1・2 章)。決まりは
  `lib/appearance-choice.js` の `planAppearanceChoice` (ビルド中に
  `tests/test-appearance-choice.js` が確かめる)。
- 色は `lib/glass.js` (丸はトグルの丸と同じ。触れたとき・名前・押せない
  とき (自動の鍵が無い古いスキーマ) は端末の区画と同じ値で、ビルド中に
  android-continuity の stylesheet と突き合わせる)。寸法は `stylesheet.css`
  (端末の区画の操作の列と同じ)。キーボードで選ぶと、丸の外に 1px の隙間を
  空けてアクセントの輪 (2px) が出る。輪は丸を包む部品の縁で描き、
  box-shadow は使わない (St は外側の影を丸の下いっぱいに敷くので、半透明の
  丸の地から透けて丸ごと青く見えた)。

### 設定アプリ (外観)

- 「外観」の 3 枚のカードのうち、今の外観のカードにアクセントの輪 (3px) が
  付くようになった。以前はダークでも輪が出ず、どれを選んでいるか見分け
  られなかった (desktop/themes/gtk4-macos.css の共通のボタンの規則が、
  アプリの輪の規則に勝っていた)。
- 「自動」のカードの記号が、無い名前 (`circle-half-filled-symbolic`) を指して
  赤い「画像なし」になっていたのを `dark-mode-symbolic` (◐) にし、下地を
  上下に分けて「自動」の文字が読めるようにした。

### ロック画面

- ロック画面のクイック設定にある外観の切り替えは、GNOME の「ダークスタイル」
  のまま。ロック中は macos-desktop が止まるので、名前・場所・書く値とも上流
  どおり (切ると `default`、入れると `prefer-dark`)。ロック画面そのものは
  `'unlock-dialog'` が `'restrictive'` の `prefer-dark` を受け継ぐので
  `default` をダークと読み、切っても見た目は変わらない。ロックを解くと
  `'user'` モードは `default` をライトと読むので、ライトになる。以前 (ダーク
  固定のころ) は、ここで切ると GTK4 / libadwaita のアプリだけがライトになり、
  Shell はダークのままだった。
- 「自動」の途中にここで予定と逆にしたときは、ロックを解いたときに自動が
  切れ、選んだ外観が残る (2 章)。

### GTK3 (Flatpak)

- Flatpak の GTK3 アプリ (GIMP・Audacity・Remmina・LibreOffice・
  Thunderbird・Dropbox・LocalSend など。Chrome・Discord・Obsidian などの GTK が
  描く部分 (メニュー・ダイアログ) も) が、ホストと同じ `Ringo-Dark`
  で描かれるようになった。以前はサンドボックスからテーマが見えず
  (flatpak 1.16.6 `common/flatpak-run.c:1043-1055` はアイコンしか渡さない)、
  明るい Adwaita の上に `~/.config/gtk-3.0/gtk.css` の暗い規則が重なった形
  (ボタンの文字が読みにくいところがあった) だった (3 章の GTK3 の行)。

- 見た目は変わらないが、ログインのたびに次のものを置く: `~/.themes/Default`・
  `~/.themes/Emacs` (GTK3 のキーテーマ + 代わりのパレット)、
  `~/.themes/WhiteSur-{Light,Dark}-macOS` (控えのリンク)、Flatpak の全体の
  上書き設定の `~/.themes:ro`。`gtk-key-theme` が空の文字列なら既定の
  `Default` に戻す (この機体の値は空だった。キー操作は変わらない: GTK の
  `Default` はコメントだけのファイルで、束縛はコードの中にある)。

### GTK3 のツールチップ (2026-09-28)

- GTK3 のアプリのツールチップが、意図どおりの暗いガラス
  (`rgba(42, 45, 56, 0.86)` に同じ光沢) になった。以前はツールチップの規則
  (要素名だけの `tooltip`、詳細度 0,0,1) が窓の地の規則 `window, .background`
  (0,1,0) と `.background:backdrop` (0,2,0) に負け、地が窓の色になっていた。
  ライトでは明るい地に WhiteSur の明るい字 (`#d3d7df`) が載って字が消えた。
  ダークでは不透明な窓の色 (`rgb(18, 20, 27)`) だったので読めたが、この変更で
  少し明るく青みのある、14% 透ける地になる (ダークで変わる見た目)。
  GTK の地の色を描いて測るアプリも同じ色になる: GTK のテーマを使う Google
  Chrome と Electron のアプリ (Discord・Obsidian・VSCodium など)、
  Thunderbird。Chrome のツールチップは、ライトでは塗りつぶした灰色の箱に
  なっていた (desktop/themes/gtk3-macos.css。desktop/ringo/ui/test_gtk_palette.py
  の TooltipBackground が確かめる)。
- GTK3 のツールチップのまわりの灰色の四角が消えた (ライトでもダークでも)。
  ツールチップに付けていた浮いた面の外側の影 (`0 18px 46px`) が、影の余白を
  持たないツールチップの窓の端で四角く切れていた。ツールチップは内側の線だけに
  した。窓の影は WhiteSur の `tooltip.csd decoration` (`0 1px 3px`) が付け、その
  角をツールチップと同じ 16px にそろえた。

### Kdenlive

- 配色が Kdenlive の既定の BreezeDark から `RingoDark` になった
  (2026-09-27 の追加。3 章の Kdenlive の行)。地が Breeze の青みのある灰から
  無彩色の灰 (窓 `#242424`・一覧 `#1e1e1e`) に、選択が Breeze の水色から
  macOS の青 (`#0058d0`) に、タイムラインで選んだクリップの縁が橙から黄に
  なる。Kdenlive の「設定 > カラーテーマ」で BreezeDark を選び直せば前の
  配色に戻り、以後は補助スクリプトが触らない。
- 窓枠が Qt の描く灰色の丸のボタンから、ほかの窓と同じ信号になった
  (XWayland で動かすため)。

## 8. この変更を入れるとき (switch の後)

`nixos-rebuild switch` は、動いている GNOME Shell の JS を入れ替えない。
一方で、次の 2 つはその場で入れ替わる。

- user-theme 拡張が、スキーマごとシステムから消える (Shell テーマは
  `lib/appearance.js` が読むようにした)。
- macos-desktop の `stylesheet.css` が、色を持たない新しいものになる (色は
  Liquid Glass の生成する stylesheet へ移った)。

そのため、ログインし直すまでに拡張が止まって動き直す (画面をロックして
解く、拡張を切って入れる) と、user-theme が有効化で落ちて Shell テーマが
既定に戻り、macos-desktop は古い JS のまま新しい `stylesheet.css` を読んで、
コントロールセンターと通知の色が欠ける。新しい設定アプリの「外観」でライトを
選ぶと、古い Shell には `lib/appearance.js` が無いので、アプリだけがライトに
なった混ざった見た目になる。どれもログインし直せば直る。

1. switch したら、すぐにログアウトしてログインし直す。それまでは画面を
   ロックしない (ロックしてしまったら、解いてからログアウト)、設定アプリの
   「外観」を開かない。常駐している GNOME ソフトウェアも古いまま残っている
   が、ログアウトで終わる (ログアウトしないなら `gnome-software --quit`)。
2. ライトを初めて試す前に、もう一度ログアウトしてログインする (ダークの
   ままなら要らない)。
   新しい `~/.config/gtk-3.0/gtk.css`・`~/.config/gtk-4.0/gtk.css` を置くのは、
   ログインのたびに走る `macos-desktop-settings.service`
   (`apply-ringo-desktop`、oneshot で 5〜7 秒ほど)。これは
   `graphical-session.target` に WantedBy と明示的な After= で繋ぎ
   (desktop/ringo/default.nix)、GNOME の準備後に他のセッションアプリと
   並んで走る。WantedBy だけでは systemd が暗黙に target より前へ
   順序付けし、oneshot の完了まで target と後続アプリを待たせるので、
   After= を省かない。GTK 3 と GTK 4 は gtk.css を起動時に 1 度だけ読み、後で
   書き換わっても読み直さない (2026-09-27 に Xvfb 上の GTK 3.24.52 と
   4.22.4 で、起動後に gtk.css を書き換えても色が変わらないことを確かめた)。
   switch 後の最初のログインでは、先に起動したプロセスが古いシート (ダークの
   色を直に書いたもの) のまま残ることがある。ダークでは見た目が同じなので
   気づかないが、ライトにするとその窓だけダークか混ざった形になる。2 回目の
   ログインからはファイルがもう新しいので起きない。もう一度ログインする
   代わりに、ログインと同時に起動したアプリを終わらせて開き直してもよい。
3. 外観を切り替えたとき、起動中の Qt / KDE のアプリ (Kvantum・KDE の配色を
   使うもの) は、起動し直すまで前の外観のまま (CopyQ だけは補助スクリプトが
   起こし直す。3 章の表)。これは switch の後に限らず、切り替えるたびのこと。
4. Kdenlive の配色ファイルと XWayland の上書きは、switch の後の最初の
   ログインで `apply-ringo-desktop` が置く。それまでは補助スクリプトも
   Kdenlive の設定に名前を書かない (「KDE の配色 … がまだ無い」を stderr へ
   出すだけ)。ログインの時に Kdenlive を開いていたら、終わらせて開き直す
   (Kdenlive は配色と窓の種類を起動時にしか決めない)。
5. GTK3 のツールチップの修正 (7 章) は `~/.config/gtk-3.0/gtk.css` と各
   Flatpak の写しに入る (switch で `macos-desktop-settings.service` が走り直すか、
   次のログインで置き換わる)。GTK3 のアプリと Chrome は起動時にしか読まないので、
   開き直す (Chrome は裏で動き続けることがあるので `chrome://restart`)。
   Kdenlive の歓迎画面の角丸 (3 章の Kdenlive の行) は macos-desktop 拡張の
   変更なので、ログインし直してから。

## アクセントカラー

macOS Desktop は、アクセントカラーとして **9 色** を提供します。表示順は macOS のピッカーに合わせ、マルチカラー、ブルー、パープル、ピンク、レッド、オレンジ、イエロー、グリーン、グラファイト です。選択値は拡張設定 `accent-color-choice` に保存し、同時に GNOME のネイティブ設定 `org.gnome.desktop.interface` の `accent-color` へ橋渡しします。選択した色は次回のログイン後も維持します。

**マルチカラー（壁紙からの Matugen 自動抽出）**: `accent-color-choice` が `multicolor` の場合、`ringo-appearance-apply` は現在の壁紙（ライト時は `picture-uri`、ダーク時は `picture-uri-dark`、`picture-options` が `none` のときは `primary-color`）から `matugen`（`InioX/matugen`、`scheme-tonal-spot`）で Material You パレットを自動抽出し、全アプリケーション層へ反映します。最も近い GNOME ネイティブアクセントは `multicolor-native-accent` と `org.gnome.desktop.interface accent-color` へ同期します。グラファイトはネイティブでは `slate` へ対応付けます。

外部アプリが GNOME の teal などを設定した場合は、書き戻さず「システムのカラー」と表示します。

色見本の出典について説明します。ライトモードの HEX 値は、現在の GNOME 標準アクセントカラーの 72% と白の 28% を混ぜた、この構成専用の配色です。ダークモードの色見本は、従来どおり Apple 公式画像からの sRGB 画素計測を参考とした値です。なお、Apple の画像は macOS 27 版に固定されているわけではなく、実機での `NSColor` 実測値でもない点にご注意ください。

| 色 | Light | Dark |
|---|---|---|
| ブルー | `#6ea6ec` | `#0079fe` |
| パープル | `#b076c3` | `#a650a7` |
| ピンク | `#e18db6` | `#f74f9f` |
| レッド | `#ed6877` | `#ff5257` |
| オレンジ | `#f28947` | `#f7811a` |
| イエロー | `#d7a947` | `#ffc600` |
| グリーン | `#71b27d` | `#62ba47` |
| グラファイト | `#97a6b3` | `#8c8c8c` |

`org.gnome.desktop.interface accent-color` を唯一の情報源とします。ピッカーや設定項目は増やさず、teal 含む9色をネイティブ列挙値として扱います。Shell は `-st-accent-color` を直接使用し、ライトでは `st-mix(native, white, 72%)` と対比色 `#1c1c1e`、ダークではネイティブと白を用います。GTK4 の `@accent_bg_color` は二重明るさを防ぐためネイティブ値を維持し、表示上のみ混合します。

テーマ名は以下のように生成されます。対応する変種がない GTK アプリはベーステーマへフォールバックしますが、Qt/KDE/Fcitx でアセットが不足する場合は現在の設定を保持します。

| 環境 | テーマ名パターン |
| :--- | :--- |
| Shell (Base) | `WhiteSur-{Light,Dark}-macOS` |
| GTK3/4 | `WhiteSur-{Light,Dark}-macOS-{native}` |
| Qt/KDE/Fcitx | `MacOSAccent{Light,Dark}-{native}` |

Strata のブラウザ画面（汎用ブラウザではなく本拡張の UI）は既存のモデルポーリングを利用し、`XDG_STATE_HOME/ringo-appearance-apply/accent.json` を介して状態を同期します。マルチカラー有効時は詳細パレットを `XDG_STATE_HOME/ringo-appearance-apply/matugen-palette.json`、GTK 4 用オーバーライドを `~/.config/gtk-4.0/matugen-colors.css`、汎用 CSS 変数を `~/.config/matugen/colors.css` へ書き出します。追加のタイマーやデーモンは不要です。Music や Open Voice などのカスタムアプリもアクセントを継承しますが、ロゴやステータス色などの独自ブランドカラーは保持されます。

アップグレード後は GNOME Shell の JS キャッシュ更新のため一度ログアウト/ログインが必要です。既存の GTK/Qt アプリは設定読み込みのため一度再起動が必要な場合があり、KDE 等は起動時にパレットを読むため即時反映されないことがあります。第三者アプリの編集を強制終了することはありません。色の出典（macOS 27 NSColor 実測値ではない）や HEX テーブルに関する既存の注意書きは有効です。ライトモードのコントラストは最悪ケースで検証済みですが、ダークモードの黄色と白の組み合わせでは約 3.07:1 となるため、全色で 4.5:1 を保証するものではありません。

参照:

- [Apple macOS 27 外観の「カラー」設定](https://support.apple.com/ja-jp/guide/mac-help/mchlp1225/27/mac/27)
- [Apple Human Interface Guidelines Color](https://developer.apple.com/design/human-interface-guidelines/color)
- [Apple 公式ピッカー画像 Light](https://developer.apple.com/tutorials/images/com.apple.HIG/colors-accent-colors-picker-multicolor@2x.png)
- [Apple 公式ピッカー画像 Dark](https://developer.apple.com/tutorials/images/com.apple.HIG/colors-accent-colors-picker-multicolor~dark@2x.png)
- 技術的相互参照: `accent.py`, `appearance.py`, `desktop/APPEARANCE.md`
