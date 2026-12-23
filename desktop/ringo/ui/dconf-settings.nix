# desktop/ringo/ui/dconf-settings.nix — 毎ログイン時に dconf へ流し込む宣言。
#
# ここに書いたキーは dconf load で上書きされ続ける。設定アプリ
# (pkgs/system-settings-rs.nix の schema.rs と、表を使わないページ) や拡張が
# 実行中に書くキーを書いてはいけない (アプリで変えた値が次のログインで
# 戻ってしまう)。衝突は ./apply.nix の settingsFile がビルド時に検査する。
{ lib, spotlight, macosTrayIcon }:

let
  gv = lib.gvariant;

  desktopSettings = {
    # HiDPI / スケーリングについて (2026-08-17 に調査し、1x 維持を選択):
    #
    #   DP-2   1920x1080 / 600x340mm → 実効 81.1 DPI (主モニター)
    #   HDMI-1 1920x1080 / 600x330mm → 実効 81.7 DPI (縦向き設置)
    #
    # macOS の Retina は概ね 200 DPI 以上を前提にした 2x で、この 81 DPI は
    # その 1/2 以下。等倍が正しく、scaling-factor / text-scaling-factor は
    # 既定 (1 / 1.0) のままにする。ここに書いていないのは意図的な「何もしない」
    # であり、調べていないという意味ではない。
    #
    # 分数スケーリング (scale-monitor-framebuffer) も採らない。下の
    # chromeFlatpakFlags が Chrome を XWayland に固定しており (Fcitx の候補
    # ウィンドウを安定させるため)、XWayland クライアントは分数スケーリングで
    # ぼやける。この解像度で得るものが無い一方、日本語入力の安定と引き換えに
    # なるため割に合わない。
    # ■ 設定アプリが持つキーはここに書かない
    #
    # このブロックは毎回のログインで dconf load により上書きされる
    # (systemd.user.services.ringo-desktop-settings)。そのため、設定アプリ
    # (pkgs/system-settings-rs.nix の schema.rs) が扱うキーをここへ書くと、
    # アプリで変えた値が次のログインで元に戻り、「設定が保存されない」
    # という不具合になる。
    #
    # 以下は設定アプリが持っているのでここから外した (2026-08-19):
    #   clock-format / clock-show-seconds / clock-show-weekday /
    #   cursor-size / enable-animations / font-antialiasing (schema.rs)
    #   color-scheme
    #
    # color-scheme は schema.rs の表には無い。外観のページ (appearance.py) が
    # 自前のコードで書く (Settings の cd3fc56 から)。2026-09-27 からは
    # 「ライト」「ダーク」「自動」の 3 つになり、ライト・ダークでは
    # macos-desktop 拡張の appearance-auto を降ろしてから prefer-light /
    # prefer-dark を、自動では appearance-auto だけを書く
    # (system-settings の appearance.rs)。コントロールセンターの
    # 外観の 3 択と、自動のときの拡張 (lib/appearance.js) も同じ 2 つを
    # 書く。どちらもここに置くと、ログインのたびに利用者の選んだ外観が
    # 戻るので書かない。既定値が要るならシステムの dconf だけに置く
    # (./dconf-defaults.nix)。
    #
    # 外した結果、初期値は GNOME の既定になる。見た目を macOS へ寄せる値
    # (ダークモードなど) は、利用者が設定アプリで一度選べばそのまま残る。
    #
    # ■ 外観のキーもここに書かない (2026-09-27、desktop/ringo/docs/APPEARANCE.md §3)
    #
    # gtk-theme・icon-theme は macos-desktop 拡張の lib/appearance.js が外観の
    # 切り替えのたびに書く。ここに書くと次のログインでダークの名前へ戻る。
    # 既定値 (ダークの名前) は ./dconf-defaults.nix がシステムの dconf にだけ
    # 置く。color-scheme・壁紙 (picture-uri・picture-uri-dark・
    # picture-options)・glass-tint・appearance-auto・user-theme の name、
    # 設定アプリが schema.rs の外で書く電源・サウンド・メディア・アプリごとの
    # 通知のキーと合わせ、ここへ入れるとビルドが落ちる (./apply.nix の
    # settingsFile の OUTSIDE_SCHEMA)。
    #
    # なお設定アプリが触るキーと同じキーはここへ入れない (./apply.nix)。
    "org/gnome/desktop/interface" = {
      clock-show-date = true;
      cursor-theme = "Ringo-Cursor-Dark";
      document-font-name = "Geist 11";
      enable-hot-corners = false;
      font-hinting = "slight";
      font-name = "Geist 11";
      gtk-enable-primary-paste = false;
      monospace-font-name = "Fira Mono 10";
      overlay-scrolling = true;
    };

    # focus-mode は設定アプリが持つのでここには書かない。
    # 望ましい値は "click" (macOS と同じ、クリックしたウィンドウが前面へ)。
    "org/gnome/desktop/wm/preferences" = {
      action-double-click-titlebar = "toggle-maximize";
      button-layout = "close,minimize,maximize:";
      raise-on-click = true;
      titlebar-font = "Geist SemiBold 11";
    };

    # Files(RS) starts in a roomy icon canvas, uses compact 64 px artwork and
    # keeps metadata in the list view instead of crowding icon labels.  These
    # are ordinary Nautilus preferences and remain editable after login.
    "org/gnome/nautilus/preferences" = {
      always-use-location-entry = false;
      click-policy = "double";
      date-time-format = "simple";
      default-folder-viewer = "icon-view";
      default-sort-in-reverse-order = false;
      default-sort-order = "name";
      open-folder-on-dnd-hover = true;
      recursive-search = "local-only";
      show-directory-item-counts = "local-only";
      show-image-thumbnails = "local-only";
    };

    "org/gnome/nautilus/icon-view" = {
      captions = [ "none" "none" "none" ];
      default-zoom-level = "small-plus";
    };

    "org/gnome/nautilus/list-view" = {
      default-column-order = [
        "name"
        "size"
        "type"
        "date_modified"
        "date_created"
        "owner"
        "group"
        "permissions"
        "mime_type"
        "where"
        "date_modified_with_time"
        "date_accessed"
        "recency"
        "starred"
      ];
      default-visible-columns = [ "name" "size" "date_modified" ];
      default-zoom-level = "small";
      use-tree-view = false;
    };

    "org/gnome/nautilus/window-state" = {
      initial-size = gv.mkTuple [ (gv.mkInt32 1120) (gv.mkInt32 720) ];
      maximized = false;
    };

    # Overview 検索の並び順を macOS の Spotlight に寄せる。Spotlight は
    # 「アプリ → 計算 → ファイル → その他」の順で結果を出す (アプリは Shell
    # 自身が扱い、この一覧の対象外なので、実質は計算から始まる)。
    #
    # 電卓のプロバイダーは単位換算も担当する ("100cm in inch" など)。ファイル
    # より上に置かないと、数式がファイル名の部分一致に埋もれる。
    #
    # ここで宣言するのは所有者を構成ファイルに移すため。以前はユーザー DB に
    # だけ存在し、どこで決まっているのか追えない状態だった。
    "org/gnome/desktop/search-providers" = {
      sort-order = [
        "org.gnome.Calculator.desktop"
        "org.gnome.Nautilus.desktop"
        "org.gnome.Settings.desktop"
        "org.gnome.Contacts.desktop"
        "org.gnome.clocks.desktop"
        "org.gnome.Weather.desktop"
        "org.gnome.Characters.desktop"
        "org.ringo.Software.desktop"
      ];
      # 既定でも空だが、過去にユーザー DB へ書き込まれた値が残ると特定の
      # プロバイダーだけ黙って消えるため、空であることを明示しておく。
      disabled = gv.mkEmptyArray gv.type.string;
    };

    # dynamic-workspaces / edge-tiling / workspaces-only-on-primary は
    # 設定アプリが持つのでここには書かない (上の interface と同じ理由)。
    # 望ましい値と、その理由は次のとおり。アプリの既定値を決めるときや、
    # 挙動がおかしいと感じたときの手掛かりとして残しておく。
    #
    #   dynamic-workspaces = true
    #     macOS の Space は常に「使っている数 + 空き 1 個」で、システム環境
    #     設定に固定数の指定がない。GNOME の動的ワークスペースが同じ振る舞い。
    #   edge-tiling = true
    #     画面端へのドラッグで半分に吸い付く。
    #   workspaces-only-on-primary = false
    #     macOS の Space はすべてのディスプレイで独立して切り替わる。GNOME で
    #     false にすると全画面が一緒に動くので、こちらのほうが macOS に近い。
    "org/gnome/mutter" = {
      auto-maximize = false;
      center-new-windows = true;
    };

    # Omarchy 4.0 準拠のワークスペース・ウィンドウ操作キーバインド。
    #
    #   Super + ←/→/↑/↓            方向によるウィンドウフォーカス移動
    #   Super + Shift + ←/→/↑/↓    タイル入れ替え / 半分スナップ
    #   Super + Alt + ←/→/↑/↓      Tile Assistant 左右・上下半分タイル
    #   Super + Tab / Shift+Tab    次 / 前のワークスペース
    #   Super + Ctrl + Tab         直前のワークスペースへ戻る
    #   Super + 1..9               指定のワークスペースへ直接移動 (0 は ringo-shell で 10)
    #   Super + Shift + 1..9       ウィンドウをワークスペースへ移動 (追従)
    #   Super + W / Q              ウィンドウを閉じる
    #   Super + F / Ctrl+F         フルスクリーン Space
    #   Super + Alt + F            最大化 (タイル)
    #   Super + M                  最小化
    #   Super + Ctrl + L           画面をロック
    #   Super + K                  キーボードショートカット一覧
    #
    # ringo-shell は match_tiling_keybinding を後に評価するため、tiling 側からも
    # <Super>Left/Right/Up/Down を必ず外して <Super><Alt> 系に統一する。
    "org/gnome/desktop/wm/keybindings" = {
      close = [ "<Super>w" "<Super>q" "<Alt>F4" ];
      minimize = [ "<Super>m" ];
      toggle-fullscreen = [ "<Super>f" ];
      toggle-maximized = [ "<Super><Alt>f" ];

      switch-to-workspace-left = [ "<Super><Shift>Tab" "<Super>Page_Up" "<Super>KP_Prior" "<Control><Alt>Left" ];
      switch-to-workspace-right = [ "<Super>Tab" "<Super>Page_Down" "<Super>KP_Next" "<Control><Alt>Right" ];
      move-to-workspace-left = [ "<Super><Shift>Page_Up" "<Super><Shift>KP_Prior" "<Control><Shift><Alt>Left" ];
      move-to-workspace-right = [ "<Super><Shift>Page_Down" "<Super><Shift>KP_Next" "<Control><Shift><Alt>Right" ];

      switch-to-workspace-1 = [ "<Super>1" "<Super>Home" ];
      switch-to-workspace-2 = [ "<Super>2" ];
      switch-to-workspace-3 = [ "<Super>3" ];
      switch-to-workspace-4 = [ "<Super>4" ];
      switch-to-workspace-5 = [ "<Super>5" ];
      switch-to-workspace-6 = [ "<Super>6" ];
      switch-to-workspace-7 = [ "<Super>7" ];
      switch-to-workspace-8 = [ "<Super>8" ];
      switch-to-workspace-9 = [ "<Super>9" ];

      move-to-workspace-1 = [ "<Super><Shift>1" ];
      move-to-workspace-2 = [ "<Super><Shift>2" ];
      move-to-workspace-3 = [ "<Super><Shift>3" ];
      move-to-workspace-4 = [ "<Super><Shift>4" ];
      move-to-workspace-5 = [ "<Super><Shift>5" ];
      move-to-workspace-6 = [ "<Super><Shift>6" ];
      move-to-workspace-7 = [ "<Super><Shift>7" ];
      move-to-workspace-8 = [ "<Super><Shift>8" ];
      move-to-workspace-9 = [ "<Super><Shift>9" ];

      switch-to-workspace-up = gv.mkEmptyArray gv.type.string;
      switch-to-workspace-down = gv.mkEmptyArray gv.type.string;
      move-to-workspace-up = gv.mkEmptyArray gv.type.string;
      move-to-workspace-down = gv.mkEmptyArray gv.type.string;

      switch-windows = [ "<Alt>Tab" ];
      switch-windows-backward = [ "<Alt><Shift>Tab" ];
      switch-applications = gv.mkEmptyArray gv.type.string;
      switch-applications-backward = gv.mkEmptyArray gv.type.string;

      # Super + Space は Nix-Spotlight が所有する。入力ソース切替は Omarchy と同じ Super + I。
      switch-input-source = [ "<Super>i" "XF86Keyboard" ];
      switch-input-source-backward = [ "<Super><Shift>i" "<Shift>XF86Keyboard" ];
    };

    # Nix-Spotlight の呼び出し。macOS の Command + Space に対応する。
    #
    # カスタムキーバインドは「キー自体の定義」と「親リストへの登録」の 2 つが
    # 揃って初めて効く。dconf load はここ (定義) しか書けないため、登録は
    # 下の applySettings が gsettings で行う。
    "org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/spotlight" = {
      binding = "<Super>space";
      command = "${spotlight}/bin/nix-spotlight";
      name = "Ringo Spotlight — 検索する";
    };

    # 専用の検索キーも Spotlight に割り当てる。GNOME の既定の Search が先に
    # XF86Search を掴むので、通常・固定の両方の割り当てを外してから登録する。
    # あわせて Omarchy 4.0 準拠のアプリ起動・画面ロック・設定ショートカットも宣言する。
    "org/gnome/settings-daemon/plugins/media-keys" = {
      search = gv.mkEmptyArray gv.type.string;
      search-static = gv.mkEmptyArray gv.type.string;
      screensaver = [ "<Super><Control>l" ];
      terminal = [ "<Super>Return" ];
      www = [ "<Super><Shift>b" ];
      home = [ "<Super><Shift>f" ];
      calculator = [ "<Super><Shift>q" "XF86Calculator" ];
      email = [ "<Super><Shift>e" ];
      control-center = [ "<Super><Control>t" ];
    };
    "org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/spotlight-search" = {
      binding = "XF86Search";
      command = "${spotlight}/bin/nix-spotlight";
      name = "Ringo Spotlight — 検索キー";
    };
    "org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/spotlight-apps" = {
      binding = "<Super><Alt>space";
      command = "${spotlight}/bin/nix-spotlight --all-apps";
      name = "Ringo Spotlight — アプリ一覧";
    };

    # フルスクリーン Space (Omarchy 準拠の Super + F と従来の Ctrl + Super + F)。
    "org/ringo/shell/extensions/fullscreen-space" = {
      toggle-fullscreen-space = [ "<Super>f" "<Control><Super>f" ];
    };

    # Mission Control は Super 単押しで開く GNOME の Overview が担う。上端の
    # ワークスペースサムネイル帯を macOS の Spaces バーに見せる作業は、
    # themes/gnome-shell-macos.scss と、下の just-perfection の
    # workspace-switcher-size / -should-show が受け持つ。
    #
    # GNOME 既定の toggle-overview は空で、Overview は overlay-key (Super 単押し)
    # が開く。パネル左端の NixOS ロゴ (自作拡張 nixos-panel-button) は
    # 2026-09-24 から  メニューを開く (以前は Overview を開いていた)。
    # 以前は Super + ↑ と Super + s も Overview の別名に足していたが、前者は
    # tiling-assistant の最大化と、後者は GNOME 既定のクイック設定と衝突して
    # いた。どちらも本来の持ち主へ返してある。ここで toggle-overview を空へ
    # 明示するのは、GNOME 既定と同じ値でも過去に設定した dconf の値が残るため。
    "org/gnome/shell/keybindings" = {
      toggle-overview = gv.mkEmptyArray gv.type.string;
      # アプリ一覧 (Super + Alt + Space) は Nix-Spotlight (--all-apps) に割り当てる。
      toggle-application-view = gv.mkEmptyArray gv.type.string;
      toggle-quick-settings = [ "<Super><Control>o" ];
      toggle-message-tray = [ "<Super><Shift><Alt>comma" ];

      # Super + 1..9 は Space への直接移動が所有する (上の wm/keybindings を
      # 参照)。GNOME 既定ではこのキーが Dock の N 番目のアプリを起動/切替する
      # switch-to-application-N なので、明示的に空へ倒して二重割当を避ける。
      # 番号の意味を Space に統一するため 1..9 すべてを外す。Dock のアプリは
      # クリックと Super + Tab で切り替える。
      switch-to-application-1 = gv.mkEmptyArray gv.type.string;
      switch-to-application-2 = gv.mkEmptyArray gv.type.string;
      switch-to-application-3 = gv.mkEmptyArray gv.type.string;
      switch-to-application-4 = gv.mkEmptyArray gv.type.string;
      switch-to-application-5 = gv.mkEmptyArray gv.type.string;
      switch-to-application-6 = gv.mkEmptyArray gv.type.string;
      switch-to-application-7 = gv.mkEmptyArray gv.type.string;
      switch-to-application-8 = gv.mkEmptyArray gv.type.string;
      switch-to-application-9 = gv.mkEmptyArray gv.type.string;
    };

    "org/gnome/shell" = {
      enabled-extensions = gv.mkEmptyArray gv.type.string;

      # 拡張を一括で止めるスイッチ。GNOME は Shell が異常終了したときなど
      # に、これを勝手に true へ倒すことがある。そうなると下の拡張がすべて
      # 読み込まれず、Dock もパネルも角丸も消えて素の GNOME に戻る
      # (実際に 2026-08-17 に発生した)。宣言に無いと復旧のたびに手作業で
      # 戻すことになるため、false を明示して毎回のログインで上書きする。
      disable-user-extensions = false;
    };

    # Tray icons ship with each app, so their artwork never matches: Steam draws
    # a valve, Dropbox a box, blueman its own glyph.  macOS instead optically
    # balances every menu-bar item on the same 16 px grid.  Use our dedicated
    # set rather than generic WhiteSur/GNOME symbolics: consistent 1.2 px
    # rounded strokes and restrained status accents.
    #
    # 2026-09-27 から記号は *-symbolic.svg (desktop/ringo/docs/APPEARANCE.md §4)。St は
    # ファイル名が -symbolic.svg で終わるアイコンを、置かれた場所の文字色で
    # 塗り直す (gnome-shell src/st/st-icon-theme.c:1240-1245)。メニューバーの
    # 文字色は壁紙の明るさで白と黒が入れ替わる (lib/menu-bar.js) ので、記号も
    # それに付いて行く。外観で値が変わらないので、ここ (ログインのたびの
    # dconf load) に置いてよい。ストアパスが変わっても次のログインで追随する。
    #
    # custom-icons is a(sss): (indicator id, normal icon, attention icon).
    # The id is the StatusNotifierItem Id property, readable over D-Bus with
    #   gdbus call --session --dest <bus> --object-path <path> \
    #     --method org.freedesktop.DBus.Properties.GetAll org.kde.StatusNotifierItem
    #
    # Id を足し替えたら desktop/themes/gnome-shell-macos.scss の
    # #panel:overview .appindicator-icon-<Id> の並びも合わせる。あちらは
    # この 4 つの記号だけを Overview でも不透明な白に保つ規則で、合わないと
    # その記号が Overview で WhiteSur の白 0.85 に沈む (エラーは出ない)。
    #
    # Left alone on purpose:
    #   Fcitx    - the glyph reports the current input mode (あ / A); replacing
    #              it would hide which mode is active.
    #   Sunshine - its id is regenerated per launch (trayid25431, trayid43021…),
    #              so no fixed id can match it.
    #   Chromium - its chrome_status_icon_N id is allocated dynamically.
    "org/ringo/shell/extensions/appindicator" = {
      # The glyphs are recoloured by St from the panel's text colour.  Keeping
      # the extension's Clutter effects neutral preserves that colour and the
      # tiny orange attention/synchronisation state (class="warning") instead
      # of crushing the artwork back into a single over-bright silhouette.
      icon-saturation = 0.0;
      icon-brightness = 0.0;
      icon-contrast = 0.0;
      icon-size = gv.mkInt32 16;
      icon-opacity = gv.mkInt32 255;
      custom-icons = {
        _type = "gvariant";
        type = "a(sss)";
        # Absolute store paths deliberately bypass each application's private
        # IconThemePath (Dropbox ships one inside its Flatpak sandbox), while
        # the package reference keeps every SVG alive in the system closure.
        value = "[('blueman', '${macosTrayIcon "macos-tray-bluetooth-symbolic"}', '${macosTrayIcon "macos-tray-bluetooth-attention-symbolic"}'), ('CopyQ_copyq', '${macosTrayIcon "macos-tray-clipboard-symbolic"}', '${macosTrayIcon "macos-tray-clipboard-attention-symbolic"}'), ('steam', '${macosTrayIcon "macos-tray-game-symbolic"}', '${macosTrayIcon "macos-tray-game-symbolic"}'), ('dropbox-client-5', '${macosTrayIcon "macos-tray-dropbox-symbolic"}', '${macosTrayIcon "macos-tray-dropbox-sync-symbolic"}')]";
        __toString = self: self.value;
      };
    };


    "org/ringo/shell/extensions/blur" = {
      # settings-version を明示的に 2 と宣言することで、Blur my Shell の
      # update_from_old_settings による旧設定からの強制上書き（dash-to-dock の
      # blur 有効化など）を防ぎ、Overview のみぼかすという現在の意図を維持する。
      settings-version = gv.mkInt32 2;
      brightness = 0.72;
      color-and-noise = true;
      noise-amount = 0.0;
      noise-lightness = 0.0;
      sigma = gv.mkInt32 42;
    };

    # ■ ぼかしを使うのは Overview だけ (2026-08-19)
    #
    # この拡張が担当する面のうち、有効にしてあるのは下の overview 1 つで、
    # 残りはすべて blur = false にしてある。
    #
    # 理由は、この環境ではぼかし面を角丸にできないこと。extension.js の
    # _update_rounded_blur_found() が
    #
    #   if (!NativeDynamicBlurEffect.supports_corner_radius)
    #       this._settings.ROUNDED_BLUR_FOUND = false;
    #
    # と判定しており、実機では false だった (dconf の rounded-blur-found で
    # 確認できる)。この場合ぼかし面は矩形で描かれるので、角丸を持つ面に
    # 掛けると角の外へ四角がはみ出す。拡張側の *-corner-radius をテーマの
    # 値へ揃えて試したが変化しなかった。角丸そのものが効かない以上、半径を
    # 何にしても同じである。
    #
    # Overview だけ残せるのは、あそこが全画面の背景で角丸を持たないため。
    # 壁紙をぼかす効果は CSS の半透明では代替できない (背後がぼけずに透ける)
    # ので、ここだけは実効がある。
    #
    # 角丸を持つ面 (メニュー・OSD・通知・アプリフォルダなど) の質感は、
    # themes/gnome-shell-macos.scss の半透明な背景色と border-radius が
    # 受け持つ。ぼかしが無くてもガラスとしては成立する。
    #
    # Mutter が supports_corner_radius を備えたら (rounded-blur-found が
    # true になったら) 各セクションを true へ戻してよい。そのときは拡張側の
    # *-corner-radius を CSS の border-radius と揃えること。
    "org/ringo/shell/extensions/blur/overview" = {
      blur = true;
      brightness = 0.52;
      customize = true;
      sigma = gv.mkInt32 42;
      style-components = gv.mkInt32 3;
    };

    # アプリフォルダ (Launchpad のフォルダを開いたときの面)。切ってある。
    #
    # 理由は下の popup と同じで、この環境ではぼかし面を角丸にできないため。
    # .app-folder-dialog は border-radius 24px を持つので、ぼかすと角の外へ
    # 四角がはみ出す。面の色と角丸はテーマ側が持っているので、切っても
    # ガラス感は残る。詳しくは popup のコメントを参照。
    "org/ringo/shell/extensions/blur/appfolder" = {
      blur = false;
      brightness = 0.55;
      customize = true;
      sigma = gv.mkInt32 40;
      style-dialogs = gv.mkInt32 1;
    };

    # パネル。ぼかしは切ってある (上の「Overview だけ」を参照)。
    #
    # パネルは corner-radius = 0 の帯なので角の問題は起きないが、方針を
    # 「Overview 以外は切る」で揃えた。見た目は themes/ の #panel が持つ
    # 半透明の背景色 (rgba(14, 16, 22, 0.08)) が受け持つ。
    #
    # override-background も false にする。true のままだとこの拡張が
    # パネルの背景を差し替えたうえで、ぼかしだけが無い状態になり、
    # テーマ側の #panel の指定と食い違う。ぼかしを使わないなら、背景は
    # テーマに任せるのが筋である。
    "org/ringo/shell/extensions/blur/panel" = {
      blur = false;
      brightness = 0.78;
      corner-radius = gv.mkInt32 0;
      customize = true;
      override-background = false;
      sigma = gv.mkInt32 42;
      static-blur = false;
      unblur-in-overview = false;
    };

    "org/ringo/shell/extensions/blur/dash-to-dock" = {
      # GNOME 50's dynamic blur allocates a zero-width Cogl texture while
      # Dash2Dock Lite magnifies or hides its fake dash.  That stalls the same
      # transitions the material is meant to enrich.  The patched Dock draws
      # its own translucent gradient, incident edge, and shadow; keep live
      # wallpaper blur for the panel/overview instead.
      blur = false;
      brightness = 0.68;
      corner-radius = gv.mkInt32 24;
      customize = true;
      override-background = true;
      pipeline = "pipeline_default_rounded";
      sigma = gv.mkInt32 36;
      static-blur = false;
      unblur-in-overview = false;
    };

    # Application-window effects attach to the same MetaWindow actors that the
    # Magic Lamp extension deforms. Applying blur to every window makes minimize
    # and restore animation lose frames or stop entirely, so keep compositor
    # blur scoped to Shell chrome and let GTK provide the application material.
    "org/ringo/shell/extensions/blur/applications" = {
      blur = false;
      enable-all = false;
      opacity = gv.mkInt32 255;
      static-blur = false;
      # blur = false のあいだ下の値は効かないが、GUI から一度でも
      # ブラーを入れると採用される。有効化したときに突然この層だけ
      # 他と違う質感にならないよう、パネルやオーバービューと同じ
      # 値で固定しておく。
      brightness = 0.82;
      corner-radius = gv.mkInt32 16;
      customize = true;
      dynamic-opacity = false;
      sigma = gv.mkInt32 42;
      blur-on-overview = false;
    };

    # ロック画面。ぼかしは切ってある (上の「Overview だけ」を参照)。
    #
    # 全画面なので角の問題は起きないが、方針を揃えた。GNOME 既定の
    # ロック画面も壁紙を暗く落とすので、切っても極端には変わらない。
    "org/ringo/shell/extensions/blur/lockscreen" = {
      blur = false;
      brightness = 0.38;
      customize = true;
      sigma = gv.mkInt32 56;
    };

    # 以下の 3 つは、これまで一度も宣言していなかった。
    #
    # 宣言しないと dconf には何も書かれないが、拡張は自分のスキーマの既定値
    # で動く。そしてこの 3 つの blur は既定が true である。つまり「設定した
    # 覚えが無いのに有効」という状態が続いていた。dconf を読んでも現れない
    # ので、有効になっていること自体に気づけない。
    #
    # スクリーンショットのプレビューとウィンドウ一覧は角丸を持つ面なので、
    # 上と同じ理由で四角がはみ出していたはずである。方針どおり明示的に切る。
    #
    # 既定値に頼らず、使わないものも false と書いておく。そうしないと上流が
    # 既定を変えたときに黙って有効へ戻る。
    "org/ringo/shell/extensions/blur/coverflow-alt-tab" = {
      blur = false;
    };

    "org/ringo/shell/extensions/blur/screenshot" = {
      blur = false;
    };

    "org/ringo/shell/extensions/blur/window-list" = {
      blur = false;
    };

    # メニュー・OSD・通知・スイッチャー・ダイアログのぼかし。切ってある。
    #
    # ■ 切る理由: この環境では角丸のぼかしが描けない
    #
    # blur-my-shell の popup は、対象をスタイルクラスで名指しして拾い
    # (components/popup/targets.js)、その上に自前のぼかし面を敷く。
    #
    #   popup-menu-content / notification-banner / quick-settings …
    #   osd-window / resize-popup / switcher-list / modal-dialog …
    #
    # ところが、そのぼかし面を角丸にできるかどうかは Mutter 側の実装に
    # 依存する。extension.js の _update_rounded_blur_found() が
    #
    #   if (!NativeDynamicBlurEffect.supports_corner_radius)
    #       this._settings.ROUNDED_BLUR_FOUND = false;   // 角を丸められない
    #
    # と判定しており、実機では false だった (dconf の rounded-blur-found
    # でも確認できる)。この場合ぼかし面は矩形で描かれ、テーマがいくら
    # border-radius を指定しても、その外側に四角がはみ出す。
    #
    # 拡張側の *-corner-radius をテーマの値 (18/18/16/24) へ揃えて試したが
    # 変化しなかった。角丸そのものが効かない以上、半径を何にしても同じで
    # ある。したがってこの項目群は残しても意味が無いので消した。
    #
    # ■ 症状と切り分け
    #
    # 「角丸の外に四角い枠が出る」。エラーは一切出ず見た目だけが崩れるので、
    # テーマの CSS (階調・box-shadow) を疑って何度も往復した。CSS を直しても
    # 直らないときは、ここを false にして四角が消えるかを見るのが早い。
    # 消えればこちら (ぼかし) が原因である。
    #
    # ■ 見た目への影響
    #
    # メニューや OSD の背景がぼけなくなる。ただし面そのものは
    # themes/gnome-shell-macos.scss が半透明の背景色で描いており、
    # 角丸もそちらが持っているので、ガラス感は保たれる。
    #
    # Mutter が supports_corner_radius を備えたら (rounded-blur-found が
    # true になったら) blur = true へ戻してよい。そのときは上記の
    # *-corner-radius を CSS の border-radius と揃えて書くこと。
    "org/ringo/shell/extensions/blur/popup" = {
      blur = false;
    };

    # 自作の統合拡張。パネル・Dock・ウィンドウの角丸・最小化の Genie・
    # Space スクロールを持つ。
    #
    # 以前はこの位置に just-perfection / dash2dock-lite /
    # rounded-window-corners-reborn / compiz-alike-magic-lamp-effect の
    # 設定が 4 ブロック (合計 130 行あまり) 並んでいたが、それらの値は
    # すべて拡張側へ定数として持たせた。外から変えられるのは Dock の
    # 出しかただけで、それがこの 2 つ。
    #
    # この 2 つを dconf で固定しないのは、設定アプリ
    # (pkgs/system-settings-rs.nix) から変えられるようにしているため。
    # 固定するとログインのたびに走る ringo-desktop-settings が
    # dconf load で上書きしてしまい、アプリで変えても次のログインで戻る。
    # 既定値はスキーマ側 (どちらも true) が持つ。

    "org/ringo/shell/extensions/tiling" = {
      maximize-with-gap = true;
      screen-bottom-gap = gv.mkInt32 8;
      screen-left-gap = gv.mkInt32 8;
      screen-right-gap = gv.mkInt32 8;
      screen-top-gap = gv.mkInt32 8;
      single-screen-gap = gv.mkInt32 8;
      window-gap = gv.mkInt32 8;
      # タイル操作でフォーカスが移ったときに一瞬光る枠の色。既定のままだが、
      # 拡張の更新で既定が変わると macOS 風の配色から浮くので固定する。
      focus-hint-color = "rgb(111,131,150)";
      # v55 で入ったレイアウト選択 (ドラッグ中に画面上端へタイル候補が出る)。
      # スキーマの既定は true。有効だとマウスでウィンドウを掴むたびに上端へ
      # 候補が覗き、上端へのドラッグが「最大化のみ」になって長押しでの上半分
      # タイルが無くなる。v54 までの操作感を保つため切る (既定値に頼らない)。
      enable-layout-picker = false;

      # Omarchy 4.0 では Super + 矢印がフォーカス移動のため、Tile Assistant の
      # 半分タイルは Super + Alt + 矢印（およびテンキー KP_*）に割り当てる。
      tile-left-half = [ "<Super><Alt>Left" "<Super>KP_4" ];
      tile-right-half = [ "<Super><Alt>Right" "<Super>KP_6" ];
      tile-top-half = [ "<Super><Alt>Up" "<Super>KP_8" ];
      tile-bottom-half = [ "<Super><Alt>Down" "<Super>KP_2" ];
      tile-maximize = [ "<Super><Alt>f" "<Super>KP_5" ];
      restore-window = [ "<Super>KP_0" ];
    };

    # ---- 以下は実機の dconf にあって宣言が無かったもの -------------------
    #
    # 宣言が無いキーは dconf load が触らないので、一度手で変えた値や、
    # インストール時の既定がそのまま残り続ける。再インストールや別マシンへ
    # 移したときに再現しないので、外観と操作に関わるものは書いておく。
    #
    # 書かないものもある。基準は次のとおり。
    #
    #   ・設定アプリ (pkgs/system-settings-rs.nix) が持つキー
    #     … アプリで変えられるようにしてあるので固定しない。固定すると
    #       ログインのたびに走る dconf load が上書きし、アプリで変えても
    #       次のログインで戻る。schema.rs の 46 キー (2026-09-27 のビルドの
    #       検査が数えた値) と、表を使わないページが書くキー (外観・電源・
    #       サウンド・メディア・アプリごとの通知。./apply.nix の
    #       OUTSIDE_SCHEMA)。
    #   ・GNOME 設定でしか扱えないもの (画面の解像度、Wi-Fi、プリンター)
    #     … そもそも dconf に無いか、機器ごとに変わる。
    #   ・アプリが自分の状態を書く枝 (ウィンドウの大きさ、最近使った項目、
    #     virt-manager の VM 一覧など)
    #     … 設定ではなく状態なので固定する意味が無い。
    #   ・壁紙 (org/gnome/desktop/background)
    #     … 気分で変えるもの。固定すると GNOME の壁紙選択が効かなくなる。

    # 日本語キーボード。入力ソースは fcitx5 が別に持ち、既定の xkb 配列
    # (sources) はシステム設定から変更してログインをまたいで維持できるよう
    # dconf-defaults.nix に置いている。
    "org/gnome/desktop/input-sources" = {
      xkb-options = gv.mkEmptyArray gv.type.string;
    };

    # 支援技術。どちらも使わない。screen-reader が何かの拍子に有効になると
    # 読み上げが始まって操作できなくなるので、明示的に切っておく。
    "org/gnome/desktop/a11y/applications" = {
      screen-magnifier-enabled = false;
      screen-reader-enabled = false;
    };

    # Super + ←/→ は自作拡張のタイル操作が持つ (上の tile-left-half)。
    # Mutter 側の同名の割り当てを空にしないと、両方が反応して取り合いになる。
    # 過去にここを奪われてタイル機能が死んだことがある。
    "org/gnome/mutter/keybindings" = {
      toggle-tiled-left = gv.mkEmptyArray gv.type.string;
      toggle-tiled-right = gv.mkEmptyArray gv.type.string;
    };

    # ロック画面 (screensaver) の背景の色と配置。前から固定している値で、
    # 2026-09-27 に確かめた限り見た目には効いていない。GNOME Shell 50.4 の
    # ロック画面は org.gnome.desktop.background をぼかして描き
    # (js/ui/unlockDialog.js:712、BackgroundManager の既定のスキーマは
    # js/ui/background.js:693)、screensaver から読むのは lock-enabled・
    # lock-delay・user-switch-enabled・restart-enabled だけ。
    # GNOME 設定の背景パネルは壁紙を選ぶとこの 4 キーも書く
    # (cc-background-panel.c:405-454) が、ここが次のログインで戻す。
    # 衝突検査の OUTSIDE_SCHEMA に入れていない理由は desktop/ringo/ui/apply.nix。
    # picture-uri は同じパネルが書くので書かない。lock-enabled と
    # lock-delay は設定アプリが持つので書かない。
    "org/gnome/desktop/screensaver" = {
      color-shading-type = "solid";
      picture-options = "zoom";
      primary-color = "#ff7800";
      secondary-color = "#000000";
    };

    # Launchpad のフォルダ。
    #
    # 既定では他ディストリビューション由来の空フォルダ (YaST = openSUSE、
    # X-Pardus-Apps = Pardus) も並ぶ。この環境では中身が無く、Launchpad に
    # 空の枠だけが出るので、実際に使う 2 つに絞る。
    #
    # folder-children を宣言すると、ここに書いたものだけが表示される。
    # 個々のフォルダの中身 (apps / categories) は GNOME が既定で持つので
    # 書かない。
    "org/gnome/desktop/app-folders" = {
      folder-children = [ "System" "Utilities" ];
    };

  };
in
desktopSettings
