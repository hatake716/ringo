# desktop/macos/theme-assets.nix — テーマ・設定ファイルの derivation 群。
#
# GNOME Shell テーマ、GTK の仕上げシート、fcitx5 テーマ、Kvantum (Qt)、
# qt5ct/qt6ct、Chrome の起動フラグなど、「配布される実体」をここで作る。
# 配布経路 (apply-ringo-desktop) は ./apply.nix。
{ pkgs, chromeRenderNode ? null }:

let
  inherit (pkgs) lib;
  ringoAssets = import ./assets.nix { inherit pkgs; };

  # GTK の仕上げシートはライトとダークの両方の色を持つ (desktop/ringo/docs/APPEARANCE.md、
  # 2026-09-27)。色は @define-color のパレットに集め、ライトを既定、ダークを
  # @media (prefers-color-scheme: dark) で定義し直す。GTK は定義の無い名前を
  # 黙って透明にするので、名前の漏れと CSS 変数の対のずれは gtk-palette.py が
  # ビルド時に落とす。
  ringoBuildTool = "${pkgs.localPackages.ringo-tools-rs}/bin/ringo-build-tool";
  ringoVerify = "${pkgs.localPackages.ringo-tools-rs}/bin/ringo-verify";

  # GTK 3.24 は @media を読めないので、シートをビルド時に分ける
  # (gtk-palette.py の説明を参照):
  #   gtk.css               規則。~/.config/gtk-3.0/gtk.css (USER 優先度) に置く
  #   palette-light.css     テーマ Ringo-Light の gtk-3.0/gtk.css へ
  #   palette-dark.css      テーマ Ringo-Dark の gtk-3.0/gtk.css へ
  #   palette-fallback.css  代わりのパレット。下の gtk3KeyThemes へ
  # 規則が使う色の名前は、いま選ばれているテーマから解決される。外観の
  # 切り替えは lib/appearance.js が gtk-theme の名前を差し替えるだけで、
  # GTK3 のアプリにも再起動なしで届く。
  gtk3RingoSheets = pkgs.runCommand "gtk3-macos-sheets" { } ''
    mkdir -p "$out"
    ${ringoBuildTool} gtk-palette gtk3 ${../themes/ringo-gtk3.css} \
      "$out/gtk.css" "$out/palette-light.css" "$out/palette-dark.css" \
      "$out/palette-fallback.css"
  '';
  gtk3RingoCss = "${gtk3RingoSheets}/gtk.css";

  # GTK 4/libadwaita intentionally ignores most third-party GTK themes, so a
  # small finishing sheet is more reliable than replacing the whole palette.
  # GTK 4.22 は ~/.config/gtk-4.0/gtk.css の provider を
  # gtk-interface-color-scheme に束ねているので、@media がそのまま効く
  # (gtk/gtksettings.c:1118-1161)。
  #
  # Finder のシートはここへ含めない。上流のセレクタ (headerbar / row など)
  # だけで書いてあるので、全アプリへ配ると無関係なアプリまで Finder の
  # 見た目になってしまう。あちらは Nautilus 本体の style.css へ直接
  # 連結する (desktop/ringo/default.nix の overlay)。検査だけはここで一緒に
  # 行う (同じパレットの約束で書かれ、この derivation は必ずビルドされる)。
  gtk4RingoCss = pkgs.runCommand "ringo-gtk4.css" { } ''
    ${ringoBuildTool} gtk-palette check \
      ${../themes/ringo-gtk4.css}

    # 検査そのものの単体テスト (壊したシートで落ちることを含む)。GTK3 と
    # 組み込みのテーマの材料が要る試験 (代わりのパレット) はここでは飛び、
    # 下の gtk3KeyThemes が材料を揃えて STRICT で全部を走らせる。
    mkdir -p "$TMPDIR/themes"
    ln -s ${../themes/ringo-gtk3.css} "$TMPDIR/themes/ringo-gtk3.css"
    ln -s ${../themes/ringo-gtk4.css} "$TMPDIR/themes/ringo-gtk4.css"
    RINGO_BUILD_TOOL=${ringoBuildTool} GTK_PALETTE_THEMES="$TMPDIR/themes" \
      ${ringoVerify} gtk-palette

    cp ${../themes/ringo-gtk4.css} "$out"
  '';

  # 外観ごとの GTK テーマ (desktop/ringo/docs/APPEARANCE.md §4)。lib/appearance.js が
  # org.gnome.desktop.interface gtk-theme をこの 2 つの名前の間で差し替える。
  #
  #   gtk-3.0/  MacTahoe の gtk.gresource + gtk.css (MacTahoe の読み込み
  #             + 上の GTK3 のパレット)
  #   gtk-4.0/  MacTahoe の gtk.gresource + gtk.css (MacTahoe の読み込みだけ)。
  #             libadwaita のアプリは使わない (Adwaita-empty に固定される)。
  #             素の GTK4 のアプリ用。
  #
  #   gtk-2.0/  Optional assets if provided; GTK3/4 required.
  #
  # gtk-dark.css は gtk.css と同じ中身にする。WhiteSur-Light の gtk-dark.css は
  # ダークの CSS を読むので、gtk-application-prefer-dark-theme が残っている
  # と、ライトのテーマ名でもダークで描かれてしまう (GTK 3.24.52 はこの値を
  # settings.ini からしか読まない)。同じ中身にしておけば、その設定が残って
  # いても外観はテーマの名前だけで決まる。
  #
  # gnome-shell/ は同じ名前のディレクトリへ ./shell-theme.nix が作る。
  # ここでは作らない (systemPackages の合成で衝突するため)。
  ringoGtkThemes = pkgs.runCommand "whitesur-gtk-macos" {
    nativeBuildInputs = [ pkgs.glib.dev ];
  } ''
    src=${ringoAssets.themes}/share/themes
    import_line='@import url("resource:///org/gnome/theme/gtk.css");'

    for variant in Light Dark; do
      upstream="$src/Ringo-Base-$variant"
      name="Ringo-$variant"
      dir="$out/share/themes/$name"
      palette=${gtk3RingoSheets}/palette-$(echo "$variant" | tr 'A-Z' 'a-z').css

      # 上流の前提。MacTahoe の gtk.css は gresource の中身を読むだけの
      # 1 行で、実体は gtk.gresource にある。この形が変わったら、黙って
      # 素の Adwaita に落ちるのではなくビルドを落とす。
      # GTK2 is optional: if the directory exists, it must contain gtkrc.
      if [ -d "$upstream/gtk-2.0" ]; then
        test -f "$upstream/gtk-2.0/gtkrc"
      fi
      for gtk in gtk-3.0 gtk-4.0; do
        test -f "$upstream/$gtk/gtk.gresource"
        test "$(cat "$upstream/$gtk/gtk.css")" = "$import_line"
        # grep -q は一致すると入力を閉じ、pipefail の下で gresource が
        # SIGPIPE (141) になる。出力だけ捨て、一覧は最後まで読む。
        gresource list "$upstream/$gtk/gtk.gresource" | grep -Fx /org/gnome/theme/gtk.css > /dev/null
      done

      mkdir -p "$dir"
      # GTK の素材を実体にして写し、Flatpak からも辿れるようにする。
      cp -rL "$upstream/gtk-3.0" "$upstream/gtk-4.0" "$upstream/metacity-1" "$dir/"
      if [ -d "$upstream/gtk-2.0" ]; then
        cp -rL "$upstream/gtk-2.0" "$dir/"
      fi
      chmod -R u+w "$dir"

      {
        echo "/* $name — Ringo-Base-$variant に macOS 27 の色の名前を足したもの。"
        echo " * 規則は ~/.config/gtk-3.0/gtk.css (desktop/themes/ringo-gtk3.css) が持つ。"
        echo " * desktop/ringo/docs/APPEARANCE.md を参照。 */"
        echo "$import_line"
        echo
        cat "$palette"
      } > "$dir/gtk-3.0/gtk.css"
      cp "$dir/gtk-3.0/gtk.css" "$dir/gtk-3.0/gtk-dark.css"

      echo "$import_line" > "$dir/gtk-4.0/gtk.css"
      cp "$dir/gtk-4.0/gtk.css" "$dir/gtk-4.0/gtk-dark.css"

      cat > "$dir/index.theme" <<EOF
    [Desktop Entry]
    Type=X-GNOME-Metatheme
    Name=$name
    Comment=Ringo-Base-$variant with the macOS 27 palette (desktop/ringo/docs/APPEARANCE.md)
    Encoding=UTF-8

    [X-GNOME-Metatheme]
    GtkTheme=$name
    CursorTheme=Ringo-Cursor-Dark
    ButtonLayout=close,minimize,maximize:
    EOF
    done

    for name in Ringo-Light Ringo-Dark; do
      for gtk in gtk-3.0 gtk-4.0; do
        cmp "$out/share/themes/$name/$gtk/gtk.css" "$out/share/themes/$name/$gtk/gtk-dark.css"
      done
    done
  '';

  # GTK3 のキーテーマ Default と Emacs に、代わりのパレット
  # (palette-fallback.css) を足したもの (desktop/themes/ringo-gtk3.css の冒頭の
  # 「名前の無いテーマで描かれるとき」)。apply-ringo-desktop が ~/.themes へ
  # 写し、Flatpak には全体の上書き ~/.themes:ro で見せる (./apply.nix)。
  #
  # なぜキーテーマか: GTK 3.24.52 がどのテーマの下にも積む provider のうち、
  # テーマより低い優先度にあるのはキーテーマだけ (gtk/gtksettings.c:
  # テーマは settings_init_style で PRIORITY_SETTINGS (400)、キーテーマは
  # settings_update_provider で PRIORITY_THEME (200))。GTK3 は @名前 を優先度の
  # 高い provider から探すので (gtk/gtkstylecascade.c の get_color)、
  # Ringo-* が持つ名前はテーマの値が勝ち、それ以外のテーマ
  # (組み込みの HighContrast・Adwaita、GTK_THEME で選んだもの、見つからずに
  # 落ちた Adwaita) のときだけここが引かれる。キーテーマは
  # gtk_css_provider_get_named (<名前>, "keys") で探され、組み込みの resource
  # (/org/gtk/libgtk/theme/<名前>/gtk-keys.css) が無いので
  # $XDG_DATA_HOME/themes → ~/.themes → $XDG_DATA_DIRS の順に見る
  # (gtk/gtkcssprovider.c の _gtk_css_find_theme)。~/.themes はサンドボックスの
  # 中でも同じパスなので、Flatpak も最初の起動から読む。
  #
  # 組み込みのテーマと同じ名前 (HighContrast など) のテーマを置く手は効かない。
  # GTK3 は名前でテーマを探すとき、先に libgtk の resource を見る
  # (_gtk_css_provider_load_named。2026-09-27 に Xvfb で確かめた)。
  #
  # 元の中身は GTK のものを先に置く。Default はコメントだけ (束縛はコードの
  # 中にある)、Emacs は @binding-set。どちらも名前の定義を持たない。
  # キーテーマの名前 (gtk-key-theme) が空だとキーテーマ自体が読まれないので、
  # apply-ringo-desktop が空の値を消して既定の 'Default' に戻す。
  #
  # 検査そのものの単体テスト (test_gtk_palette.py) もここで走らせる。GTK3 の
  # PyGObject と、libgtk-3 と whitesur-gtk-theme から取り出した組み込みの
  # テーマの CSS が揃うのがここなので、STRICT にして材料が無い試験は
  # 飛ばさずに落とす (上の gtk4RingoCss でも同じ試験が走るが、そちらでは
  # 材料の要る試験は飛ぶ)。
  gtk3KeyThemes = pkgs.runCommand "gtk3-macos-key-themes" {
    nativeBuildInputs = [
      pkgs.stdenv.cc
      pkgs.pkg-config
      pkgs.glib.dev
    ];
    buildInputs = [ pkgs.gtk3 ];
  } ''
    upstream=${pkgs.gtk3}/share/themes
    fallback=${gtk3RingoSheets}/palette-fallback.css

    for name in Default Emacs; do
      test -f "$upstream/$name/gtk-3.0/gtk-keys.css"
      dir="$out/share/themes/$name/gtk-3.0"
      mkdir -p "$dir"
      {
        cat "$upstream/$name/gtk-3.0/gtk-keys.css"
        echo
        echo "/* 代わりのパレット (desktop/themes/ringo-gtk3.css の @media (palette: fallback))。"
        echo " * Ringo-* 以外のテーマで ~/.config/gtk-3.0/gtk.css の色の名前を"
        echo " * 解決する。キーテーマはテーマより低い優先度なので、名前を持つテーマでは"
        echo " * 使われない。desktop/macos/theme-assets.nix の gtk3KeyThemes を参照。 */"
        cat "$fallback"
      } > "$dir/gtk-keys.css"
    done

    mkdir -p "$TMPDIR/themes" "$TMPDIR/builtin"
    ln -s ${../themes/ringo-gtk3.css} "$TMPDIR/themes/ringo-gtk3.css"
    ln -s ${../themes/ringo-gtk4.css} "$TMPDIR/themes/ringo-gtk4.css"

    # 別名の先の名前を確かめる材料。名前が Adwaita・HighContrast・
    # HighContrastInverse のテーマは、GTK3 がこの resource から読む。
    libgtk=${pkgs.gtk3}/lib/libgtk-3.so.0
    for path in Adwaita/gtk-contained.css Adwaita/gtk-contained-dark.css \
                HighContrast/gtk-contained.css HighContrast/gtk-contained-inverse.css; do
      gresource extract "$libgtk" "/org/gtk/libgtk/theme/$path" \
        > "$TMPDIR/builtin/$(echo "$path" | tr / -)"
    done
    for variant in Light Dark; do
      gresource extract \
        ${pkgs.whitesur-gtk-theme}/share/themes/WhiteSur-$variant/gtk-3.0/gtk.gresource \
        /org/gnome/theme/gtk.css > "$TMPDIR/builtin/WhiteSur-$variant.css"
    done

    cc ${./tests/gtk3_css_probe.c} $(pkg-config --cflags --libs gtk+-3.0) -o "$TMPDIR/gtk3-css-probe"

    RINGO_BUILD_TOOL=${ringoBuildTool} GTK_PALETTE_THEMES="$TMPDIR/themes" \
      GTK_PALETTE_BUILTIN="$TMPDIR/builtin" \
      GTK_PALETTE_KEY_THEMES="$out/share/themes" \
      GTK_PALETTE_GTK_THEMES=${ringoGtkThemes}/share/themes \
      RINGO_GTK3_CSS_PROBE="$TMPDIR/gtk3-css-probe" \
      GTK_PALETTE_STRICT=1 \
      ${ringoVerify} gtk-palette
  '';

  fcitxRingoTheme = pkgs.runCommand "fcitx5-ringo-glass-theme" {
    nativeBuildInputs = [ pkgs.librsvg ];
  } ''
    # ライトの ringo-glass-light とダークの ringo-glass (desktop/ringo/docs/APPEARANCE.md §4)。
    # fcitx5 本体は Theme / DarkTheme / UseDarkTheme で両方を自分で切り替え、
    # アプリ側の候補窓 (fcitx5-gtk / fcitx5-qt) には補助スクリプト
    # ringo-appearance-apply が Theme= を書き換えて知らせる。
    render_theme() {
      local src="$1"
      local theme_dir="$out/share/fcitx5/themes/$2"

      mkdir -p "$theme_dir"
      cp "$src/theme.conf" "$theme_dir/theme.conf"
      rsvg-convert "$src/panel.svg" -o "$theme_dir/panel.png"
      rsvg-convert "$src/highlight.svg" -o "$theme_dir/highlight.png"
      rsvg-convert -w 24 -h 24 "$src/prev.svg" -o "$theme_dir/prev.png"
      rsvg-convert -w 24 -h 24 "$src/next.svg" -o "$theme_dir/next.png"

      # theme.conf が参照する画像がすべてあること。名前がずれると fcitx5 は
      # 黙って地の無い候補窓を出す。
      local image
      for image in $(sed -n 's/^Image=//p' "$theme_dir/theme.conf" | sort -u); do
        if [ ! -f "$theme_dir/$image" ]; then
          echo "$2: theme.conf が参照する $image が無い" >&2
          exit 1
        fi
      done
    }

    render_theme ${../themes/fcitx5-ringo} ringo-glass
    render_theme ${../themes/fcitx5-ringo-light} ringo-glass-light
  '';

  # Qt 側の外観は ../qt-theme.nix が所有する。ここにあるのは「設定ファイルを
  # ホストと Flatpak の私有 home へ配る」処理だけで、その配布経路 (applySettings)
  # がこのファイルにあるため同居している。
  #
  # Kvantum のテーマ探索は $XDG_CONFIG_HOME/Kvantum/<名前>/<名前>.kvconfig
  # という形。上流の whitesur-kde は share/Kvantum/WhiteSur/ の中に WhiteSur
  # (ライト) と RingoDark の 2 組を入れている。ダーク側は以前から
  # RingoDark/ という名前で取り出していた (配布先の既存のディレクトリと
  # 同じ形を保つ)。ライト側は WhiteSur/ へ。どちらを使うかは
  # kvantum.kvconfig の theme= で、補助スクリプト ringo-appearance-apply が
  # 外観に合わせて書き換える (Kvantum は Qt アプリの起動時にしか読まない)。
  kvantumRingo = pkgs.runCommand "kvantum-ringo" { } ''
    src=${pkgs.whitesur-kde}/share/Kvantum/WhiteSur
    # 上流の構成が変わって名前が消えたら、黙って外観が戻るのではなく
    # ビルドを落とす (この層の他のパッチと同じ作法)。
    for file in WhiteSur.kvconfig WhiteSur.svg WhiteSurDark.kvconfig WhiteSurDark.svg; do
      test -f "$src/$file"
    done

    dark_dir="$out/share/Kvantum/RingoDark"
    mkdir -p "$dark_dir"
    install -m 0644 "$src/WhiteSurDark.kvconfig" "$dark_dir/RingoDark.kvconfig"
    install -m 0644 "$src/WhiteSurDark.svg"      "$dark_dir/RingoDark.svg"

    # whitesur-kde 2024-11-18 の WhiteSur.kvconfig:81 は 16 進が 7 桁の
    # 壊れた色 (#fffff74)。周りの inactive.*.color が「地の色 + 74」の形
    # (#f5f5f574・#fafafa74) なので #ffffff74 が意図。上流が直したら
    # この置き換えは要らなくなるので、そのときはビルドを落として知らせる。
    light_dir="$out/share/Kvantum/RingoLight"
    mkdir -p "$light_dir"
    install -m 0644 "$src/WhiteSur.svg" "$light_dir/RingoLight.svg"
    test "$(grep -cx 'inactive\.base\.color=#fffff74' "$src/WhiteSur.kvconfig")" -eq 1
    #
    # 同じファイルは、窓が非アクティブのときの文字を不透明度 45% (末尾の 74)
    # にする行を 16 持つ。普通の文字の #33333374 が 9 つの部品 (ボタン・
    # ツールバーとそのボタン・ドックの題・ラジオ・チェックボックス・ツール
    # ボックスのタブ・メニューバー・グループ。ItemView などはボタンから
    # 受け継ぐ)、押し込まれた状態の #24242474 が 5 つ (ツールバーのボタン・
    # ラジオ・チェックボックス・ツールボックスのタブ・タブ)、#ffffff74 が 2 つ
    # (ボタン・グループ。押し込まれたボタンの地は非アクティブでも同じ青
    # #0860f2 の buttons-toggled-inactive)。地 #f5f5f5 の上の普通の文字は
    # 157,157,157 になり、別の窓を触っただけで Kdenlive の一覧もメニューも
    # ほとんど読めなくなった (2026-09-27 に実物で測った)。普通の文字だけを
    # 消すと、非アクティブの窓で選んだタブだけが薄く残って無効に見える。
    # macOS は非アクティブの窓でも文字の色を変えないので、16 行とも消して
    # text.normal.color・text.toggle.color のまま描かせる。ダークの
    # RingoDark (薄め方が軽い) は触らない (ダークの見た目は変えない約束)。
    # 数が変わったら上流を読み直す。
    test "$(grep -cx 'text\.normal\.inactive\.color=#33333374' "$src/WhiteSur.kvconfig")" -eq 9
    test "$(grep -cx 'text\.toggle\.inactive\.color=#24242474' "$src/WhiteSur.kvconfig")" -eq 5
    test "$(grep -cx 'text\.toggle\.inactive\.color=#ffffff74' "$src/WhiteSur.kvconfig")" -eq 2
    sed -e 's/^inactive\.base\.color=#fffff74$/inactive.base.color=#ffffff74/' \
      -e '/^text\.\(normal\|toggle\)\.inactive\.color=/d' \
      "$src/WhiteSur.kvconfig" > "$light_dir/RingoLight.kvconfig"
    # (! grep は set -e で失敗として扱われないので if で落とす)
    if grep -n 'inactive\.color=' "$light_dir/RingoLight.kvconfig"; then
      echo "Kvantum のライトに非アクティブの文字の指定が残っている" >&2
      exit 1
    fi
    chmod 0644 "$light_dir/RingoLight.kvconfig"

    # 6 桁・8 桁以外の色が残っていないこと (ほかの壊れ方も見逃さない)。
    if grep -nE '=#([0-9a-fA-F]{1,5}|[0-9a-fA-F]{7}|[0-9a-fA-F]{9,})$' \
        "$light_dir/RingoLight.kvconfig" "$dark_dir/RingoDark.kvconfig"; then
      echo "Kvantum のテーマに桁数の合わない色がある" >&2
      exit 1
    fi
  '';

  # Kdenlive の配色 (KDE の .colors。desktop/themes/kde-colors の頭書き)。
  # apply-ringo-desktop がホストの ~/.local/share/color-schemes へ置き
  # (Flatpak にはグローバルの上書き xdg-data/color-schemes:ro で見える)、
  # ringo-appearance-apply が Kdenlive の設定に外観の名前を書く。
  # ファイル名 (= Kdenlive の設定に書く名前) と [General] ColorScheme がずれると
  # Kdenlive は見つからない配色としてシステムの配色へ黙って落ちるので、
  # ここで確かめる。中身 (欠けたキー・文字の読みやすさ) は補助スクリプトの
  # 試験 (KdeColorSchemeTests) が見る。
  kdeColorSchemes = pkgs.runCommand "kde-colors-ringo" { } ''
    mkdir -p "$out/share/color-schemes"
    for scheme in RingoLight RingoDark; do
      file=${../themes/kde-colors}/$scheme.colors
      grep -qx "ColorScheme=$scheme" "$file"
      install -m 0644 "$file" "$out/share/color-schemes/$scheme.colors"
    done
  '';

  # 以下の Kvantum・qt5ct/qt6ct・fcitx5 の 3 つは初回だけ置く種 (seed-once)。
  # 外観で変わるキー (Kvantum の theme=、qt5ct/qt6ct の icon_theme=、fcitx5 の
  # Theme=・DarkTheme=・UseDarkTheme=) は、そのあと補助スクリプト
  # ringo-appearance-apply がログインのたびと外観の切り替えのたびにキー単位で
  # 書き換える。
  # Kvantum と qt5ct/qt6ct の種はダークの名前のまま (補助スクリプトが走る前の、
  # 以前と同じ状態)。fcitx5 の種だけは Theme= がライトの ringo-glass-light で、
  # ダークは DarkTheme= が持つ (fcitx5 が自分で切り替える組。下の注記)。
  kvantumConfig = pkgs.writeText "kvantum-ringo.kvconfig" ''
    [General]
    theme=RingoDark
  '';

  # qt5ct / qt6ct 共通の設定。style を明示するのは、qt6 が
  # QT_STYLE_OVERRIDE を無視することがあるため (nixpkgs issue #239909)。
  #
  # standard_dialogs=xdgdesktopportal はファイル選択ダイアログを GTK ポータル
  # 経由にして、既に macOS 風になっている GTK 側の見た目へ合わせるためのもの。
  # これが無いとダイアログだけ素の Qt になる。
  #
  # [Fonts] は意図的に書いていない。QFont のシリアライズ形式は手書きすると
  # 壊れやすく、未指定ならプラットフォームテーマ側の値が使われる。フォントを
  # 固定したくなったら qt6ct の GUI で設定し、生成された general= 行を
  # ここへ転記すること (推測で書かない)。
  #
  # ファイル自体にコメント行を入れないこと。qt5ct/qt6ct は QSettings の INI
  # 形式で読み書きし、GUI から保存されると解釈できない行は捨てられる。
  qtctConfig = pkgs.writeText "qtct-ringo.conf" ''
    [Appearance]
    style=kvantum
    icon_theme=Ringo-Icons-Dark
    standard_dialogs=xdgdesktopportal
  '';

  # fcitx5 5.1.19 の classicui は UseDarkTheme=True のとき、ポータルの
  # color-scheme が 1 (ダーク) なら DarkTheme、それ以外なら Theme を使い、
  # 変われば自分で読み直す (src/ui/classic/classicui.cpp:157-210)。
  # アプリ側の候補窓は Theme しか読まないので、Theme= は
  # ringo-appearance-apply が外観に合わせて書き換える。
  fcitxClassicUiConfig = pkgs.writeText "fcitx5-classicui-ringo.conf" ''
    # Initial macOS-inspired Fcitx configuration, copied into the profile once.
    # Theme, DarkTheme and UseDarkTheme are rewritten by ringo-appearance-apply
    # at every login and appearance change; the other keys stay user-editable.
    Vertical Candidate List=False
    WheelForPaging=True
    Font=Geist 11
    MenuFont=Geist 11
    TrayFont=Geist SemiBold 10
    Theme=ringo-glass-light
    DarkTheme=ringo-glass
    UseDarkTheme=True
    UseAccentColor=True
    PerScreenDPI=False
    ForceWaylandDPI=0
    EnableFractionalScale=True
  '';

  fcitxNotificationsConfig = pkgs.writeText "fcitx5-notifications-ringo.conf" ''
    [HiddenNotifications]
    0=wayland-diagnose-kde
    1=wayland-diagnose-other
    2=wayland-diagnose-gnome
  '';

  # 補助スクリプト ringo-appearance-apply (desktop/ringo/docs/APPEARANCE.md §3・§4)。
  # GSettings を読まない層 (settings.ini・Kvantum・qt5ct/qt6ct・fcitx5 の
  # Theme=・kdeglobals) の名前を外観に合わせる。lib/appearance.js が切り替えの
  # たびに、apply-ringo-desktop がログインのたびに Rust の CLI を呼ぶ。
  #
  # kdeglobals の配色は whitesur-kde の .colors から写す。ファイル名が
  # 変わったら、黙って配色を書かずに終わるのではなくビルドを落とす。
  ringoKdeBaseColors = pkgs.runCommand "ringo-kde-base-colors" { } ''
    src=${pkgs.whitesur-kde}/share/color-schemes
    mkdir -p "$out/share/color-schemes"
    sed -e 's/^ColorScheme=.*/ColorScheme=RingoLight/' \
        -e 's/^Name=.*/Name=RingoLight/' \
        "$src/WhiteSur.colors" > "$out/share/color-schemes/RingoLight.colors"
    sed -e 's/^ColorScheme=.*/ColorScheme=RingoDark/' \
        -e 's/^Name=.*/Name=RingoDark/' \
        "$src/WhiteSurDark.colors" > "$out/share/color-schemes/RingoDark.colors"
    test -f "$out/share/color-schemes/RingoLight.colors"
    test -f "$out/share/color-schemes/RingoDark.colors"
  '';

  appearanceApply = pkgs.runCommand "ringo-appearance-apply" {
    nativeBuildInputs = [ pkgs.makeWrapper pkgs.librsvg pkgs.matugen pkgs.gtk3 ];
    meta.mainProgram = "ringo-appearance-apply";
  } ''
    colors=${ringoKdeBaseColors}/share/color-schemes
    test -f "$colors/RingoLight.colors"
    test -f "$colors/RingoDark.colors"

    makeWrapper ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-appearance-apply "$out/bin/ringo-appearance-apply" \
      --suffix PATH : ${lib.makeBinPath [ pkgs.glib pkgs.systemd pkgs.dconf pkgs.matugen pkgs.gtk3 pkgs.ffmpeg-full ]} \
      --set RINGO_APPEARANCE_KDE_COLORS "$colors" \
      --set RINGO_APPEARANCE_ACCENT_ASSETS "${accentAssets}" \
      --set RINGO_DESKTOP_SCHEMA_DIR "${pkgs.localPackages.ringo-schemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas"

    # 配布する Rust CLI を隔離した HOME で検査する。
    binary=${pkgs.localPackages.ringo-tools-rs}/bin/ringo-appearance-apply

    export HOME="$TMPDIR/home"
    mkdir -p "$HOME" "$TMPDIR/themes"
    ln -s ${../themes/fcitx5-ringo} "$TMPDIR/themes/fcitx5-ringo"
    ln -s ${../themes/fcitx5-ringo-light} "$TMPDIR/themes/fcitx5-ringo-light"
    ln -s ${../themes/kde-colors} "$TMPDIR/themes/kde-colors"
    RINGO_APPEARANCE_APPLY="$binary" RINGO_APPEARANCE_THEMES="$TMPDIR/themes" \
      RINGO_APPEARANCE_KDE_COLORS="$colors" \
      RINGO_APPEARANCE_JS=${../extensions/ringo-desktop/lib/appearance.js} \
      RINGO_APPEARANCE_DOC=${../docs/APPEARANCE.md} \
      RINGO_APPEARANCE_THEME_ASSETS_NIX=${./theme-assets.nix} \
      RINGO_APPEARANCE_APPLY_NIX=${./apply.nix} \
      RINGO_APPEARANCE_STRICT=1 \
      ${ringoVerify} appearance-apply

    RINGO_APPEARANCE_APPLY="$binary" RINGO_ACCENT_ASSETS=${accentAssets} \
      RINGO_APPEARANCE_KDE_COLORS="$colors" \
      RINGO_DESKTOP_SCHEMA_DIR="${pkgs.localPackages.ringo-schemas}/share/gnome-shell/extensions/desktop@ringo.local/schemas" \
      ${ringoVerify} accent-runtime

    # Rust バイナリ ($out/bin/ringo-appearance-apply) の結合検査 (一時 HOME + モックコマンド)
    "$out/bin/ringo-appearance-apply" --help > /dev/null
    test ! -e "$out/libexec"
    rs_home="$TMPDIR/rs-home"
    rs_cfg="$rs_home/.config"
    rs_data="$rs_home/.local/share"
    rs_state="$rs_home/.local/state"
    rs_mock="$TMPDIR/rs-mock"
    mkdir -p "$rs_cfg/gtk-4.0" "$rs_cfg/Kvantum" "$rs_cfg/fcitx5/conf" "$rs_data" "$rs_state" "$rs_mock"
    printf '[Settings]\ngtk-theme-name=Ringo-Dark\n' > "$rs_cfg/gtk-4.0/settings.ini"
    printf '[General]\ntheme=RingoDark\n' > "$rs_cfg/Kvantum/kvantum.kvconfig"
    printf 'Theme=ringo-glass\n' > "$rs_cfg/fcitx5/conf/classicui.conf"
    printf '[General]\nColorScheme=CosmicDark\n\n[Icons]\nTheme=breeze-dark\n' > "$rs_cfg/kdeglobals"
    cat > "$rs_mock/gsettings" <<'EOF'
#!/bin/sh
if [ "$1" = "get" ] && [ "$3" = "accent-color" ]; then echo "'blue'"; exit 0; fi
if [ "$1" = "get" ] && [ "$3" = "color-scheme" ]; then echo "'prefer-light'"; exit 0; fi
if [ "$1" = "get" ] && [ "$3" = "icon-theme" ]; then echo "'Ringo-Icons-Light'"; exit 0; fi
exit 0
EOF
    cat > "$rs_mock/systemctl" <<'EOF'
#!/bin/sh
exit 0
EOF
    cat > "$rs_mock/gdbus" <<'EOF'
#!/bin/sh
echo "(false,)"
EOF
    chmod +x "$rs_mock/gsettings" "$rs_mock/systemctl" "$rs_mock/gdbus"
    HOME="$rs_home" XDG_CONFIG_HOME="$rs_cfg" XDG_DATA_HOME="$rs_data" XDG_STATE_HOME="$rs_state" \
      PATH="$rs_mock:$PATH" "$out/bin/ringo-appearance-apply" light > /dev/null
    grep -q 'Ringo-Light-blue' "$rs_cfg/gtk-4.0/settings.ini"
    grep -q 'RingoAccentLight-blue' "$rs_cfg/Kvantum/kvantum.kvconfig"
    test -f "$rs_state/ringo-appearance-apply/accent.json"
    test -f "$rs_cfg/opencode/themes/ringo.json"
    test -f "$rs_cfg/opencode/cli.json"
    grep -q '"id": "ringo"' "$rs_cfg/opencode/themes/ringo.json"
    grep -q '"name": "ringo"' "$rs_cfg/opencode/cli.json"
    grep -q '"mode": "light"' "$rs_cfg/opencode/cli.json"
    HOME="$rs_home" XDG_CONFIG_HOME="$rs_cfg" XDG_DATA_HOME="$rs_data" XDG_STATE_HOME="$rs_state" \
      PATH="$rs_mock:$PATH" "$out/bin/ringo-appearance-apply" dark > /dev/null
    grep -q 'Ringo-Dark-blue' "$rs_cfg/gtk-4.0/settings.ini"
    grep -q '"mode": "dark"' "$rs_cfg/opencode/cli.json"
  '';

  # Chromium currently selects native Wayland inside the Google Chrome
  # Flatpak, but Fcitx5's candidate popup is more reliable over XWayland.
  # Cobalt, the Flatpak launcher, reads this file one argument per line.
  # Only pin `--render-node-override` when dual-GPU SP mode explicitly
  # configures a primary display PCI address.
  chromeFlatpakFlags = pkgs.writeText "chrome-flatpak-flags.conf" (
    "--ozone-platform=x11\n"
    + "--enable-gpu-rasterization\n"
    + "--enable-smooth-scrolling\n"
    + "--ignore-gpu-blocklist\n"
    + lib.optionalString (chromeRenderNode != null && chromeRenderNode != "")
      "--render-node-override=${chromeRenderNode}\n"
  );

  accentAssets = pkgs.runCommand "ringo-accent-assets" {
    nativeBuildInputs = [ pkgs.glib.dev pkgs.librsvg pkgs.stdenv.cc pkgs.pkg-config pkgs.fcitx5 ];
  } ''
    mkdir -p "$out"
    ${ringoBuildTool} accent-assets \
      --gtk-themes ${ringoGtkThemes}/share/themes \
      --kvantum ${kvantumRingo}/share/Kvantum \
      --fcitx-light ${../themes/fcitx5-ringo-light} \
      --fcitx-dark ${../themes/fcitx5-ringo} \
      --kde-light ${../themes/kde-colors/RingoLight.colors} \
      --kde-dark ${../themes/kde-colors/RingoDark.colors} \
      --icons ${pkgs.whitesur-icon-theme}/share/icons \
      --output "$out"

    for theme in "$out"/icons/*; do
      ${pkgs.gtk3}/bin/gtk-update-icon-cache --force --ignore-theme-index "$theme"
    done

    # Expose $out/themes at the standard XDG data path so that
    # environment.systemPackages places it under
    # /run/current-system/sw/share/themes.  The generator writes real
    # directories into $out/themes; this symlink is the approved root alias.
    mkdir -p "$out/share"
    ln -s ../themes "$out/share/themes"
    ln -s ../icons "$out/share/icons"

    c++ -std=c++20 ${./tests/test_fcitx_theme.cpp} $(pkg-config --cflags --libs Fcitx5Config) -o "$TMPDIR/fcitx-theme-probe"

    RINGO_BUILD_TOOL=${ringoBuildTool} RINGO_ACCENT_ASSETS="$out" \
    RINGO_FCITX_THEME_PROBE="$TMPDIR/fcitx-theme-probe" \
    RINGO_FOLDER_ICON_SOURCE=${pkgs.whitesur-icon-theme}/share/icons \
    RINGO_ACCENT_GTK_THEMES=${ringoGtkThemes}/share/themes \
      ${ringoVerify} accent-assets
    RINGO_BUILD_TOOL=${ringoBuildTool} \
      ${ringoVerify} gtk-source-compat
  '';
  normalizeAppIcons = pkgs.runCommand "ringo-normalize-app-icons" {
    nativeBuildInputs = [ pkgs.makeWrapper pkgs.gtk3 ];
    meta.mainProgram = "ringo-normalize-app-icons";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-normalize-app-icons "$out/bin/ringo-normalize-app-icons" \
      --prefix PATH : ${lib.makeBinPath [ pkgs.gtk3 ]}
    test ! -e "$out/libexec"

    RINGO_NORMALIZE_APP_ICONS="$out/bin/ringo-normalize-app-icons" \
      ${ringoVerify} normalize-app-icons
  '';

  # 外観の切り替え (desktop/ringo/docs/APPEARANCE.md) に要る、システムへ入れるもの。
  # desktop/ringo/default.nix の environment.systemPackages がこの一覧を足す。
  appearancePackages = [
    ringoAssets.artwork
    ringoAssets.wallpapers
    ringoAssets.themes
    ringoGtkThemes
    appearanceApply
    accentAssets
    normalizeAppIcons
    pkgs.matugen
  ];
in
{
  inherit appearancePackages;
  inherit gtk3RingoCss gtk4RingoCss ringoGtkThemes gtk3KeyThemes appearanceApply normalizeAppIcons;
  inherit fcitxRingoTheme;
  inherit kvantumRingo kvantumConfig qtctConfig kdeColorSchemes;
  inherit fcitxClassicUiConfig fcitxNotificationsConfig chromeFlatpakFlags;
  inherit accentAssets;
}
