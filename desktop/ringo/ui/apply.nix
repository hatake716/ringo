# desktop/ringo/ui/apply.nix — 設定の検査と、ログイン時に配る処理。
#
#   settingsFile  … dconf 宣言を INI 化し、設定アプリのキーとの衝突を
#                   ビルド時に検査したもの
#   applySettings … apply-ringo-desktop。dconf load と、Flatpak の私有 home
#                   への GTK/フォント/fcitx/Qt 設定の配布を行う。最後に
#                   ringo-appearance-apply を呼び、外観 (ライト / ダーク) で
#                   変わる名前をファイルへ揃える (desktop/ringo/docs/APPEARANCE.md)
{ lib, pkgs, desktopSettings, apps, assets, fontcfg }:

let
  rawSettingsFile = pkgs.writeText "ringo-desktop.ini"
    (lib.generators.toDconfINI desktopSettings);

  # ログイン時に再適用する値が設定アプリや拡張の変更を上書きしないよう、
  # Rust の設定項目表と専用ページのキーを照合する。トレイの SVG も実在を確認する。
  settingsFile = pkgs.runCommand "ringo-desktop-checked.ini"
    { }
    ''
      ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-build-tool check-dconf-ini \
        ${../apps/gtk-apps-rs/crates/system-settings/src} ${rawSettingsFile}
      cp ${rawSettingsFile} $out
    '';

  applySettings = pkgs.writeShellApplication {
    name = "apply-ringo-desktop";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.dconf
      pkgs.diffutils
      pkgs.fcitx5
      pkgs.glib
      pkgs.gnugrep
      pkgs.gnused
      pkgs.jq
    ];
    text = ''
      # A pre-deployment GooglebookOS fix used this specific user extension
      # symlink. GNOME gives it priority over the system's updated Dock.
      local_ext="''${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/desktop@ringo.local"
      old_dock="$HOME/.local/state/googlebook-os/dock-extension/share/gnome-shell/extensions/desktop@ringo.local"
      if [[ -L "$local_ext" && "$(readlink "$local_ext")" == "$old_dock" &&
            -f /run/current-system/sw/share/gnome-shell/extensions/dock@ringo.local/metadata.json ]]; then
        unlink "$local_ext"
      fi
      # Idempotent, backed-up migration from legacy GNOME/Pulsar dconf & user themes (Rust).
      ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-apply-helper migrate

      dconf load / < ${settingsFile}

      # 使わなくなった拡張が dconf に残した設定を消す。
      #
      # dconf load は書かれたキーを足すだけで、宣言から消えたキーには触らない。
      # そのため拡張をやめても値は残り続ける。実害は無いが、dconf を読んだとき
      # に「まだ使っている」ように見えて紛らわしい。
      #
      # 消すのは、このモジュールが過去に設定していて今は宣言していないものだけ。
      # 他のモジュールや利用者自身が持つ枝には触らない。
      #
      #   arcmenu — パネル左端のボタン 1 つのために使っていた。自作拡張
      #             nixos-panel-button へ置き換えた (2026-08-18)。
      #
      #   次の 5 つ — 機能をすべて自作の統合拡張 (macos-desktop) へ移した
      #             もの。値は拡張側の定数になっており、dconf は見ていない。
      #             実機には合計 227 キーが残っていた (2026-08-19)。
      #             vertical-workspaces だけで 142 キーある。
      #
      #   user-theme — Shell テーマは macos-desktop の lib/appearance.js が
      #             外観に合わせて自分で読み込むようにした (2026-09-27、
      #             desktop/ringo/docs/APPEARANCE.md §3)。name='Ringo-Dark' が
      #             残る。
      ringo_state="''${XDG_STATE_HOME:-$HOME/.local/state}/ringo"
      if [[ ! -e "$ringo_state/stale-gnome-extensions-v1" ]]; then
        for stale in \
          arcmenu \
          dash2dock-lite \
          gnome-wallpaper-engine \
          just-perfection \
          rounded-window-corners-reborn \
          vertical-workspaces \
          ncom/github/hermes83/compiz-alike-magic-lamp-effect \
          user-theme \
          wiggly
        do
          if [ -n "$(dconf list "/org/gnome/shell/extensions/$stale/" 2>/dev/null)" ]; then
            dconf reset -f "/org/gnome/shell/extensions/$stale/"
          fi
        done
        mkdir -p "$ringo_state"
        touch "$ringo_state/stale-gnome-extensions-v1"
      fi

      # 2026-09-27 まで dconf load が毎回書いていた gtk-theme='WhiteSur-Dark' を
      # 消す。いまの名前は WhiteSur-{Light,Dark}-macOS で、既定値 (ダーク) は
      # システムの dconf にある (./dconf-defaults.nix)。古い名前が利用者の
      # データベースに残ると、lib/appearance.js が書き換えるまで GTK3 の
      # アプリが色の名前 (@liquid_*) の無いテーマで描かれる。
      #
      # 消すのはこのモジュールが書いていた値と完全に同じときだけ。
      # lib/appearance.js や利用者が書いた値には触れない (外観のキーは
      # あちらが持つ)。icon-theme の 'WhiteSur-dark' はダークの名前と同じ
      # なので、そのままでよい。
      if [[ "$(dconf read /org/gnome/desktop/interface/gtk-theme)" == "'WhiteSur-Dark'" ]]; then
        dconf reset /org/gnome/desktop/interface/gtk-theme
      fi

      # Files(RS) を既存の「ファイル」または旧 Finder と同じ位置に一度だけピン留めする。
      # 以後は利用者の Dock 編集を維持する。
      ringo_state="''${XDG_STATE_HOME:-$HOME/.local/state}/ringo"
      if [[ ! -e "$ringo_state/ringo-files-rs-favorite-v1" ]]; then
        new_favorite="'org.ringo.FilesRs.desktop'"
        favorites="$(gsettings get org.gnome.shell favorite-apps)"
        updated_favorites="$favorites"
        if [[ "$updated_favorites" != *"$new_favorite"* ]]; then
          if [[ "$updated_favorites" == *"'org.ringo.Finder.desktop'"* ]]; then
            updated_favorites="''${updated_favorites//"'org.ringo.Finder.desktop'"/"$new_favorite"}"
          elif [[ "$updated_favorites" == *"'org.gnome.Nautilus.desktop'"* ]]; then
            updated_favorites="''${updated_favorites/"'org.gnome.Nautilus.desktop'"/"$new_favorite"}"
          fi
        fi
        if [[ "$updated_favorites" != "$favorites" ]]; then
          gsettings set org.gnome.shell favorite-apps "$updated_favorites"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-files-rs-favorite-v1"
      fi

      # ringo-terminal を既存の Ghostty / GNOME Console と同じ位置に一度だけピン留めする。
      if [[ ! -e "$ringo_state/ringo-terminal-favorite-v1" ]]; then
        new_favorite="'org.ringo.Terminal.desktop'"
        favorites="$(gsettings get org.gnome.shell favorite-apps)"
        updated_favorites="$favorites"
        if [[ "$updated_favorites" != *"$new_favorite"* ]]; then
          if [[ "$updated_favorites" == *"'com.mitchellh.ghostty.desktop'"* ]]; then
            updated_favorites="''${updated_favorites//"'com.mitchellh.ghostty.desktop'"/"$new_favorite"}"
          elif [[ "$updated_favorites" == *"'org.gnome.Console.desktop'"* ]]; then
            updated_favorites="''${updated_favorites/"'org.gnome.Console.desktop'"/"$new_favorite"}"
          fi
        fi
        if [[ "$updated_favorites" != "$favorites" ]]; then
          gsettings set org.gnome.shell favorite-apps "$updated_favorites"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-terminal-favorite-v1"
      fi

      # Ringo 自作の 4 アプリ (電卓・テキストエディター・画像/PDF ビューアー) を
      # 既存の GNOME アプリと同じ位置に一度だけ置換する。
      if [[ ! -e "$ringo_state/ringo-core-apps-favorite-v1" ]]; then
        favorites="$(gsettings get org.gnome.shell favorite-apps)"
        updated="$favorites"
        for pair in \
          "org.gnome.Calculator.desktop:org.ringo.Calculator.desktop" \
          "org.gnome.TextEditor.desktop:org.ringo.TextEditor.desktop" \
          "org.gnome.Loupe.desktop:org.ringo.ImageViewer.desktop" \
          "org.gnome.Papers.desktop:org.ringo.PdfViewer.desktop"
        do
          q="'"
          old_id="$q''${pair%%:*}$q"
          new_id="$q''${pair#*:}$q"
          if [[ "$updated" == *"$old_id"* && "$updated" != *"$new_id"* ]]; then
            updated="''${updated//"$old_id"/"$new_id"}"
          fi
        done
        if [[ "$updated" != "$favorites" ]]; then
          gsettings set org.gnome.shell favorite-apps "$updated"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-core-apps-favorite-v1"
      fi

      # Ringo ソフトウェア (App Store) を既存の GNOME Software と同じ位置に一度だけ置換する。
      if [[ ! -e "$ringo_state/ringo-software-favorite-v1" ]]; then
        old_favorite="'org.gnome.Software.desktop'"
        new_favorite="'org.ringo.Software.desktop'"
        favorites="$(gsettings get org.gnome.shell favorite-apps)"
        if [[ "$favorites" == *"$old_favorite"* && "$favorites" != *"$new_favorite"* ]]; then
          gsettings set org.gnome.shell favorite-apps "''${favorites//"$old_favorite"/"$new_favorite"}"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-software-favorite-v1"
      fi

      # Google カレンダーを既存の GNOME カレンダーと同じ位置に一度だけ置換する。
      if [[ ! -e "$ringo_state/ringo-google-calendar-favorite-v1" ]]; then
        old_favorite="'org.gnome.Calendar.desktop'"
        new_favorite="'org.nixos.GoogleCalendar.desktop'"
        favorites="$(gsettings get org.gnome.shell favorite-apps)"
        if [[ "$favorites" == *"$old_favorite"* && "$favorites" != *"$new_favorite"* ]]; then
          gsettings set org.gnome.shell favorite-apps "''${favorites/"$old_favorite"/"$new_favorite"}"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-google-calendar-favorite-v1"
      fi

      # Steam (FHS サンドボックス) など /etc/xdg/mimeapps.list が届かない環境でも
      # ~/.config/mimeapps.list が共有されて Files(RS) が既定になるよう、未設定または
      # 旧 Finder / Nautilus / Thunar が残っている場合のみ [Default Applications] を揃える。
      if [[ ! -e "$ringo_state/ringo-files-rs-directory-v1" ]]; then
        mimeapps="''${XDG_CONFIG_HOME:-$HOME/.config}/mimeapps.list"
        if [[ ! -L "$mimeapps" ]]; then
          ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-apply-helper ensure-files-rs-mimeapps "$mimeapps"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-files-rs-directory-v1"
      fi

      # Liquid Glass のアプリホワイトリストに旧 ID が残っていたら org.ringo.FilesRs へ置換する。
      if [[ ! -e "$ringo_state/ringo-files-rs-glass-whitelist-v1" ]]; then
        wl_key="/org/ringo/shell/extensions/liquid-glass/application-window-whitelist"
        wl="$(dconf read "$wl_key" 2>/dev/null || true)"
        if [[ "$wl" == *"'org.ringo.Finder'"* && "$wl" != *"'org.ringo.FilesRs'"* ]]; then
          dconf write "$wl_key" "''${wl//"'org.ringo.Finder'"/"'org.ringo.FilesRs'"}"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-files-rs-glass-whitelist-v1"
      fi

      # 旧 finder-rs の設定・portal 履歴ファイルを files-rs へ一度だけコピー移行する。
      if [[ ! -e "$ringo_state/ringo-files-rs-config-v1" ]]; then
        cfg_home="''${XDG_CONFIG_HOME:-$HOME/.config}"
        state_home="''${XDG_STATE_HOME:-$HOME/.local/state}"
        if [[ -f "$cfg_home/finder-rs/prefs.json" && ! -e "$cfg_home/files-rs/prefs.json" ]]; then
          mkdir -p "$cfg_home/files-rs"
          cp -n "$cfg_home/finder-rs/prefs.json" "$cfg_home/files-rs/prefs.json"
        fi
        if [[ -f "$state_home/finder-rs/portal-last-folders.json" && ! -e "$state_home/files-rs/portal-last-folders.json" ]]; then
          mkdir -p "$state_home/files-rs"
          cp -n "$state_home/finder-rs/portal-last-folders.json" "$state_home/files-rs/portal-last-folders.json"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-files-rs-config-v1"
      fi

      # 旧 Flatpak 版 VSCodium の settings.json を NixOS 版へ一度だけコピー移行する。
      if [[ ! -e "$ringo_state/ringo-vscodium-config-v1" ]]; then
        cfg_home="''${XDG_CONFIG_HOME:-$HOME/.config}"
        old_vsc_settings="$HOME/.var/app/com.vscodium.codium/config/VSCodium/User/settings.json"
        new_vsc_dir="$cfg_home/VSCodium/User"
        new_vsc_settings="$new_vsc_dir/settings.json"
        if [[ -f "$old_vsc_settings" && ! -L "$old_vsc_settings" && ! -e "$new_vsc_settings" ]]; then
          mkdir -p "$new_vsc_dir"
          cp -n "$old_vsc_settings" "$new_vsc_settings"
        fi
        mkdir -p "$ringo_state"
        touch "$ringo_state/ringo-vscodium-config-v1"
      fi

      # Nix-Spotlight のショートカットを親リストへ登録する。
      #
      # GNOME はカスタムキーバインドを「親リストに載っているものだけ」有効に
      # する。上の dconf load はキーの定義を書くだけでリストには触らないため、
      # ここで別途登録しないと Super + Space / 検索キーは何も起きない。
      #
      # リストは他のモジュールや利用者自身も足す共有物なので、
      # 全体を上書きせず、自分のパスが無いときだけ末尾へ足す。
      existing_shortcuts="$(gsettings get org.gnome.settings-daemon.plugins.media-keys custom-keybindings)"
      merged_shortcuts="$(${pkgs.localPackages.ringo-tools-rs}/bin/ringo-apply-helper merge-custom-keybindings "$existing_shortcuts" ${lib.escapeShellArg apps.spotlightShortcutPath} ${lib.escapeShellArg apps.spotlightSearchShortcutPath} ${lib.escapeShellArg apps.spotlightAppsShortcutPath})"
      if [[ "$merged_shortcuts" != "$existing_shortcuts" ]]; then
        gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings "$merged_shortcuts"
      fi

      # Flatpak exposes these XDG directories inside its sandbox, but a link to
      # /nix/store is unreadable there.  Install ordinary files and mark only
      # the files owned by this module, preserving unrelated user stylesheets.
      config_home="''${XDG_CONFIG_HOME:-$HOME/.config}"

      # 環境変数はサンドボックスに入らないので、Flatpak 側へは overrides
      # ファイル経由で渡す。ファイルごと上書きすると、同じ [Environment] に
      # 書く他の設定 (Qt のスタイル指定など) や、ユーザーが自分で足した
      # キーを消してしまう。必ずキー単位で読み書きすること。
      #
      # seed-once にしないのは、既にファイルがある環境へ一生届かなくなるため。
      set_flatpak_global_env() {
        local key="$1"
        local value="$2"
        local overrides_dir="$HOME/.local/share/flatpak/overrides"
        local overrides_file="$overrides_dir/global"

        mkdir -p "$overrides_dir"
        [[ -e "$overrides_file" ]] || printf '[Environment]\n' > "$overrides_file"
        grep -q '^\[Environment\]' "$overrides_file" \
          || printf '\n[Environment]\n' >> "$overrides_file"

        if grep -Fxq -- "$key=$value" "$overrides_file"; then
          return 0
        fi
        if grep -q "^$key=" "$overrides_file"; then
          sed -i "s|^$key=.*|$key=$value|" "$overrides_file"
        else
          sed -i "/^\[Environment\]/a $key=$value" "$overrides_file"
        fi
      }

      # ホスト側 environment.sessionVariables.FREETYPE_PROPERTIES と同じ値
      # (どちらも上の freetypeProperties が実体)。片方だけ変えると、ホストの
      # アプリと Flatpak のアプリで字の太さがずれる。
      set_flatpak_global_env FREETYPE_PROPERTIES \
        ${lib.escapeShellArg fontcfg.freetypeProperties}

      # Flatpak の全アプリへ見せるホストのパスを 1 つ足す ([Context] の
      # filesystems=)。上の環境変数と同じく、利用者や desktop-backup が書いた
      # ほかの項目を消さないようキー単位で扱う。同じパスの項目 (:rw や、
      # 見せないための !付き) がすでにあればそちらを尊重して何もしない。
      add_flatpak_global_filesystem() {
        ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-apply-helper add-flatpak-global-fs "$HOME/.local/share/flatpak/overrides/global" "$1"
      }

      # Flatpaks that request xdg-config/fontconfig:ro see this regular file;
      # never expose a /nix/store symlink that their sandbox cannot resolve.
      shared_fontconfig_dir="$config_home/fontconfig/conf.d"
      mkdir -p "$shared_fontconfig_dir"
      if ! cmp -s ${fontcfg.flatpakSharedFontconfig} "$shared_fontconfig_dir/99-nixos-macos-fonts.conf"; then
        install -m 0644 \
          ${fontcfg.flatpakSharedFontconfig} \
          "$shared_fontconfig_dir/99-nixos-macos-fonts.conf"
      fi

      install_managed_gtk_css() {
        local source_css="$1"
        local gtk_css_dir="$2"
        local gtk_css="$gtk_css_dir/gtk.css"
        local managed_marker="$gtk_css_dir/.nixos-macos-gtk-css"

        mkdir -p "$gtk_css_dir"
        if [[ ! -e "$gtk_css" || -L "$gtk_css" || -e "$managed_marker" ]]; then
          if [[ -f "$gtk_css" && ! -L "$gtk_css" && -e "$managed_marker" ]] && cmp -s "$source_css" "$gtk_css"; then
            return 0
          fi
          if [[ -L "$gtk_css" ]]; then
            rm -f "$gtk_css"
          fi
          install -m 0644 "$source_css" "$gtk_css"
          : > "$managed_marker"
        else
          echo "Preserving existing regular GTK stylesheet: $gtk_css" >&2
        fi
      }

      install_managed_gtk4_css() {
        local source_css="$1"
        local gtk_css_dir="$2"
        local gtk_css="$gtk_css_dir/gtk.css"
        local base_css="$gtk_css_dir/gtk4-ringo-base.css"
        local matugen_css="$gtk_css_dir/matugen-colors.css"
        local managed_marker="$gtk_css_dir/.nixos-macos-gtk-css"
        local want_css='@import url("gtk4-ringo-base.css");
@import url("matugen-colors.css");'

        mkdir -p "$gtk_css_dir"
        if [[ ! -e "$gtk_css" || -L "$gtk_css" || -e "$managed_marker" ]]; then
          if [[ -f "$base_css" && ! -L "$base_css" && -f "$matugen_css" && ! -L "$matugen_css" &&
                -f "$gtk_css" && ! -L "$gtk_css" && -e "$managed_marker" ]] &&
             cmp -s "$source_css" "$base_css" &&
             [[ "$(cat "$gtk_css")" == "$want_css" ]]; then
            return 0
          fi
          if [[ -L "$gtk_css" ]]; then
            rm -f "$gtk_css"
          fi
          install -m 0644 "$source_css" "$base_css"
          if [[ ! -e "$matugen_css" || -L "$matugen_css" ]]; then
            rm -f "$matugen_css"
            printf '/* Matugen dynamic palette (managed by ringo-appearance-apply). */\n' > "$matugen_css"
            chmod 0644 "$matugen_css"
          fi
          printf '%s\n' "$want_css" > "$gtk_css"
          chmod 0644 "$gtk_css"
          : > "$managed_marker"
        else
          echo "Preserving existing regular GTK stylesheet: $gtk_css" >&2
        fi
      }

      set_macos_decoration_layout() {
        local settings_dir="$1"
        local settings_ini="$settings_dir/settings.ini"

        mkdir -p "$settings_dir"
        if [[ -e "$settings_ini" ]] && grep -Fxq -- 'gtk-decoration-layout=close,minimize,maximize:' "$settings_ini"; then
          return 0
        fi
        if [[ ! -e "$settings_ini" ]]; then
          cat > "$settings_ini" <<'EOF'
[Settings]
gtk-decoration-layout=close,minimize,maximize:
EOF
        elif grep -q '^gtk-decoration-layout=' "$settings_ini"; then
          sed -i \
            's/^gtk-decoration-layout=.*/gtk-decoration-layout=close,minimize,maximize:/' \
            "$settings_ini"
        elif grep -q '^\[Settings\]' "$settings_ini"; then
          sed -i \
            '/^\[Settings\]/a gtk-decoration-layout=close,minimize,maximize:' \
            "$settings_ini"
        else
          cat >> "$settings_ini" <<'EOF'

[Settings]
gtk-decoration-layout=close,minimize,maximize:
EOF
        fi
      }

      set_gtk_setting() {
        local settings_dir="$1"
        local key="$2"
        local value="$3"
        local settings_ini="$settings_dir/settings.ini"

        mkdir -p "$settings_dir"
        if [[ ! -e "$settings_ini" ]]; then
          printf '[Settings]\n' > "$settings_ini"
        elif ! grep -q '^\[Settings\]' "$settings_ini"; then
          printf '\n[Settings]\n' >> "$settings_ini"
        fi

        if grep -Fxq -- "$key=$value" "$settings_ini"; then
          return 0
        fi
        if grep -q "^$key=" "$settings_ini"; then
          sed -i "s|^$key=.*|$key=$value|" "$settings_ini"
        else
          sed -i "/^\[Settings\]/a $key=$value" "$settings_ini"
        fi
      }

      remove_gtk_setting() {
        local settings_dir="$1"
        local key="$2"
        local settings_ini="$settings_dir/settings.ini"

        [[ -e "$settings_ini" ]] || return 0
        grep -q "^$key=" "$settings_ini" || return 0
        sed -i "/^$key=/d" "$settings_ini"
      }

      # 外観で変わらないキーだけをここで書く。外観で変わる
      # gtk-theme-name・gtk-icon-theme-name と、残っていると GTK3 を
      # ダークに固定する gtk-application-prefer-dark-theme は、最後に呼ぶ
      # ringo-appearance-apply が今の外観に合わせて書く (desktop/ringo/docs/APPEARANCE.md
      # §3)。ここでも書くと、ライトの利用者のログインのたびに一度ダークの
      # 名前へ戻る。
      sync_macos_gtk_settings() {
        local settings_dir="$1"

        set_gtk_setting "$settings_dir" gtk-cursor-theme-name Ringo-Cursor-Dark
        set_gtk_setting "$settings_dir" gtk-cursor-theme-size 24
        set_gtk_setting "$settings_dir" gtk-decoration-layout close,minimize,maximize:
        set_gtk_setting "$settings_dir" gtk-enable-animations true
        set_gtk_setting "$settings_dir" gtk-overlay-scrolling true
        set_gtk_setting "$settings_dir" gtk-font-name 'Geist 11'

        # colorreload-gtk-module was left by an older theme stack and GTK 4
        # reports it as an unknown setting.
        remove_gtk_setting "$settings_dir" gtk-modules
      }

      install_macos_flatpak_fontconfig() {
        local app_dir="$1"
        local fontconfig_dir="$app_dir/config/fontconfig/conf.d"
        local fontconfig_file="$fontconfig_dir/99-nixos-macos-fonts.conf"
        local font_cache_dir="$app_dir/cache/fontconfig"
        local fontconfig_tmp

        mkdir -p "$fontconfig_dir" "$font_cache_dir"
        fontconfig_tmp="$(mktemp "$fontconfig_dir/.99-nixos-macos-fonts.XXXXXX")"
        sed \
          "s|@FLATPAK_FONT_CACHE@|$font_cache_dir|g" \
          ${fontcfg.flatpakFontconfigTemplate} > "$fontconfig_tmp"
        chmod 0644 "$fontconfig_tmp"
        mv -f "$fontconfig_tmp" "$fontconfig_file"
      }

      # 外観ごとの GTK テーマ WhiteSur-{Light,Dark}-macOS (desktop/ringo/docs/APPEARANCE.md
      # §4) のうち gtk-3.0/ と、GTK3 の代わりのパレットを入れたキーテーマ
      # Default / Emacs (./theme-assets.nix の gtk3KeyThemes) を、Flatpak の
      # アプリにも見せる。
      #
      # ~/.config/gtk-3.0/gtk.css の規則は色を @liquid_* の名前でしか書かず、
      # 名前は Ringo-* が持つ (desktop/ringo/themes/ringo-gtk3.css)。テーマが
      # 見えないと GTK3 は Adwaita に落ち、名前はキーテーマの代わりのパレット
      # (テーマの標準の色への別名) でしか解決できない。どちらも見えないと面が
      # 透明になる。Flatpak は /usr/share/themes をサンドボックスへ渡さない
      # (flatpak 1.16.6 common/flatpak-run.c:1043-1055 はアイコンだけ)。
      #
      # Flatpak のサンドボックスへは、全体の上書き設定の xdg-data/themes:ro で
      # ホストの ~/.local/share/themes が各アプリの $XDG_DATA_HOME/themes
      # (~/.var/app/<id>/data/themes) へ読み取り専用で重なる (flatpak 1.16.6
      # common/flatpak-context.c:3346-3378。初めて起動するアプリも含む)。
      # Ringo-* はこの経路で届く。~/.local/share/themes にはストアへの
      # リンクではなく実体を写す (サンドボックスの中からストアはたどれない)。
      #
      # キーテーマ (代わりのパレット) は GTK 3.24 が $XDG_DATA_HOME/themes の
      # ほかに ~/.themes からも探すので (gtk/gtkcssprovider.c の
      # _gtk_css_find_theme)、~/.themes に置いて ~/.themes:ro で見せる。
      # ~/.themes/Ringo-* へのリンクと、下の Flatpak のループが作る
      # 各アプリの data/themes のリンクは、上書き設定に xdg-data/themes が
      # 無いときのための控え (重なりがあるときはサンドボックスの中から見えない)。
      #
      #   ~/.local/share/themes/Ringo-*  実体
      #   ~/.themes/Default, ~/.themes/Emacs      キーテーマの実体
      #   ~/.themes/Ringo-*              上へのリンク (控え)
      #   ~/.var/app/<id>/data/themes/WhiteSur-*  上へのリンク (控え)
      #
      # 写すのは中身が変わったとき (元のストアパスが変わったとき) だけ。
      # 同じ名前で利用者が置いたディレクトリ (目印が無いもの) は残す。
      data_home="''${XDG_DATA_HOME:-$HOME/.local/share}"
      home_themes="$HOME/.themes"
      macos_gtk_themes=(Ringo-Light Ringo-Dark)
      macos_gtk3_key_themes=(Default Emacs)

      install_macos_theme_copy() {
        local source="$1"
        local themes_dir="$2"
        local name="''${source##*/}"
        local target="$themes_dir/$name"
        local marker="$target/.ringo-theme"
        local staging

        mkdir -p "$themes_dir"
        if [[ -e "$target" && ! -e "$marker" ]]; then
          echo "Preserving existing theme directory: $target" >&2
          return 0
        fi
        if [[ -e "$marker" && "$(cat "$marker")" == "$source" ]]; then
          return 0
        fi

        staging="$(mktemp -d "$themes_dir/.$name.XXXXXX")"
        cp -rL "$source/gtk-3.0" "$staging/gtk-3.0"
        if [[ -e "$source/index.theme" ]]; then
          cp -L "$source/index.theme" "$staging/index.theme"
        fi
        printf '%s\n' "$source" > "$staging/.ringo-theme"
        chmod -R u+w,go+rX "$staging"
        rm -rf "$target"
        mv "$staging" "$target"
      }

      # <themes_dir>/Ringo-* を ~/.local/share/themes の実体へのリンクに
      # する。リンクでない同名のもの (利用者が置いたもの) は残す。
      link_macos_gtk_themes() {
        local themes_dir="$1"
        local name link

        mkdir -p "$themes_dir"
        for name in "''${macos_gtk_themes[@]}"; do
          link="$themes_dir/$name"
          if [[ -L "$link" ]]; then
            [[ "$(readlink "$link")" == "$data_home/themes/$name" ]] && continue
          elif [[ -e "$link" ]]; then
            echo "Preserving existing theme directory: $link" >&2
            continue
          fi
          ln -sfn "$data_home/themes/$name" "$link"
        done
      }

      for name in "''${macos_gtk_themes[@]}"; do
        install_macos_theme_copy \
          "${assets.ringoGtkThemes}/share/themes/$name" "$data_home/themes"
      done
      for name in "''${macos_gtk3_key_themes[@]}"; do
        install_macos_theme_copy \
          "${assets.gtk3KeyThemes}/share/themes/$name" "$home_themes"
      done
      link_macos_gtk_themes "$home_themes"
      add_flatpak_global_filesystem xdg-data/themes:ro
      # ~ は展開させない。Flatpak の filesystems= の書式で「利用者の home から」
      # の意味 (flatpak-override(1))。
      # shellcheck disable=SC2088
      add_flatpak_global_filesystem '~/.themes:ro'

      # Kdenlive の配色 (./theme-assets.nix の kdeColorSchemes。
      # desktop/ringo/docs/APPEARANCE.md 3 章の Kdenlive の行)。KDE の配色は
      # $XDG_DATA_HOME/color-schemes から探される。Flatpak の Kdenlive には、
      # 全体の上書きの xdg-data/color-schemes:ro でこのディレクトリが私有の
      # data/color-schemes の上に重なって見える (themes と同じ仕組み)。
      # この 2 つのファイルはこのモジュールのもので、中身が違えば置き直す。
      # 同じディレクトリのほかの配色 (COSMIC が置いた CosmicDark など) には
      # 触らない。名前を Kdenlive の設定へ書くのは、下で呼ぶ
      # ringo-appearance-apply (ファイルがあるのを確かめてから書く)。
      mkdir -p "$data_home/color-schemes"
      for scheme in ${assets.kdeColorSchemes}/share/color-schemes/*.colors; do
        target="$data_home/color-schemes/''${scheme##*/}"
        if ! cmp -s "$scheme" "$target"; then
          install -m 0644 "$scheme" "$target"
        fi
      done
      add_flatpak_global_filesystem xdg-data/color-schemes:ro

      # Kdenlive (Flatpak) を XWayland で動かす (desktop/ringo/docs/APPEARANCE.md 6 章)。
      # Wayland の Qt の窓枠は Qt 自身が描く (GNOME では QT_WAYLAND_DECORATION
      # の既定の adwaita) ので、灰色の丸に記号の付いたボタンになり、ほかの
      # 窓の信号 (赤・黄・緑) と揃わない。X11 の窓枠は Mutter の
      # mutter-x11-frames が GTK 4 で描き、~/.config/gtk-4.0/gtk.css の
      # windowcontrols の規則で信号になる (2026-09-27 に検証用の Shell で
      # 確かめた)。画面の倍率は 1 なので XWayland でもぼけない。入力は
      # fcitx5 の Qt の部品 (ランタイムの platforminputcontexts) が D-Bus で
      # 話すので X11 でも同じ。Chrome も同じ理由の違う面 (fcitx5) で X11 に
      # している (./theme-assets.nix の chromeFlatpakFlags)。
      #
      # 書くのはアプリ個別の上書きファイルの [Context] sockets= と
      # [Environment] QT_QPA_PLATFORM= だけで、同じファイルのほかのキー
      # (desktop-backup/flatpak-qt-theme.sh の QT_STYLE_OVERRIDE など) は残す。
      # sockets= に画面の項目 (wayland・x11・fallback-x11。! の付いたものも)
      # が 1 つでもあれば、利用者が決めたものとして両方とも触らない。項目ごとに
      # 足すと、Wayland に留めるための !x11;!fallback-x11; に !wayland を
      # 足して画面の無いアプリにしてしまう。Wayland へ戻すには
      # flatpak override --user --socket=wayland --unset-env=QT_QPA_PLATFORM
      # org.kde.kdenlive (--socket=wayland だけでは QT_QPA_PLATFORM=xcb が
      # 残って X11 のまま)。QT_QPA_PLATFORM=xcb は無くても Qt は Wayland を
      # 試してから X11 へ落ちるが、起動のたびに警告が出る。
      force_flatpak_app_x11() {
        local app="$1"
        [[ -d "$HOME/.local/share/flatpak/app/$app" || -d "/var/lib/flatpak/app/$app" ]] || return 0
        ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-apply-helper force-flatpak-x11 "$HOME/.local/share/flatpak/overrides/$app"
      }
      force_flatpak_app_x11 org.kde.kdenlive

      # gtk-key-theme が空の文字列のときは消して、スキーマの既定値 'Default' に戻す。
      #
      # GTK3 の代わりのパレット (desktop/ringo/themes/ringo-gtk3.css の冒頭、
      # ./theme-assets.nix の gtk3KeyThemes) はキーテーマ Default / Emacs に
      # 入っている。キーテーマの名前が空だと GTK3 はキーテーマを 1 つも読まず
      # (GTK 3.24.52 gtk/gtksettings.c の settings_update_key_theme は空の名前で
      # provider を作らない)、ハイコントラストなど名前の無いテーマで面が透明に
      # なる。この機体の利用者の dconf には空の文字列が入っていた (2026-09-27 に
      # dconf dump で確認。desktop-backup/dconf-gnome.ini にも同じ値があった)。
      # ホストの GTK3 は GSettings (Wayland) か gsd-xsettings の
      # Gtk/KeyThemeName (X11) で、Flatpak はポータルでこの値を受け取るので、
      # settings.ini に書いても効かない。
      #
      # 'Default' は GTK の既定の束縛そのもの (中身はコメントだけで、束縛は
      # コードの中にある) なので、キー操作は空のときと変わらない。消すのは
      # 空のときだけで、利用者が選んだ名前 (Emacs など) には触れない。
      #
      # キーテーマ (~/.themes/Default・Emacs) を置いた後で戻す。先に戻すと、
      # すでに動いている GTK3 のプロセスが GTK 同梱のコメントだけの Default を
      # 読み、代わりのパレットの無いまま終わるまで使い続ける (2026-09-27 の
      # 見直しの指摘)。
      if [[ "$(dconf read /org/gnome/desktop/interface/gtk-key-theme)" == "'''" ]]; then
        dconf reset /org/gnome/desktop/interface/gtk-key-theme
      fi

      install_managed_gtk_css ${assets.gtk3RingoCss} "$config_home/gtk-3.0"
      install_managed_gtk4_css ${assets.gtk4RingoCss} "$config_home/gtk-4.0"
      set_macos_decoration_layout "$config_home/gtk-3.0"
      set_macos_decoration_layout "$config_home/gtk-4.0"
      sync_macos_gtk_settings "$config_home/gtk-3.0"
      sync_macos_gtk_settings "$config_home/gtk-4.0"

      # No ClassicUI override existed before this module.  Seed a normal,
      # user-editable file once; preserve it after the user changes anything.
      fcitx_conf_dir="$config_home/fcitx5/conf"
      fcitx_ui_conf="$fcitx_conf_dir/classicui.conf"
      fcitx_notif_conf="$fcitx_conf_dir/notifications.conf"
      mkdir -p "$fcitx_conf_dir"
      if [[ ! -e "$fcitx_ui_conf" ]]; then
        install -m 0644 ${assets.fcitxClassicUiConfig} "$fcitx_ui_conf"
      fi
      if [[ ! -e "$fcitx_notif_conf" ]]; then
        install -m 0644 ${assets.fcitxNotificationsConfig} "$fcitx_notif_conf"
      fi

      # Qt アプリの外観 (所有者は ./qt-theme.nix)。ホストと Flatpak の私有
      # home で同じ内容を配る。Kvantum は /nix/store のシンボリックリンクを
      # サンドボックス内から解決できないので、テーマの実体もファイルとして置く。
      install_macos_qt_theme() {
        local target_config="$1"
        local kvantum_dir="$target_config/Kvantum"
        local qt_stamp_file="$kvantum_dir/.nixos-macos-qt-stamp"
        local qt_stamp="${assets.kvantumRingo}:${assets.kvantumConfig}:${assets.qtctConfig}"
        local existing_qt_stamp=""
        local theme

        if [[ -r "$qt_stamp_file" ]]; then
          IFS= read -r existing_qt_stamp < "$qt_stamp_file" || true
        fi
        if [[ "$existing_qt_stamp" == "$qt_stamp" &&
              -e "$kvantum_dir/RingoLight/RingoLight.kvconfig" &&
              -e "$kvantum_dir/RingoDark/RingoDark.kvconfig" &&
              -e "$kvantum_dir/kvantum.kvconfig" &&
              -e "$target_config/qt5ct/qt5ct.conf" &&
              -e "$target_config/qt6ct/qt6ct.conf" ]]; then
          return 0
        fi

        # ライトの WhiteSur とダークの RingoDark (desktop/ringo/docs/APPEARANCE.md §4)。
        for theme in RingoLight RingoDark; do
          mkdir -p "$kvantum_dir/$theme"
          install -m 0644 \
            ${assets.kvantumRingo}/share/Kvantum/"$theme/$theme".kvconfig \
            "$kvantum_dir/$theme/$theme.kvconfig"
          install -m 0644 \
            ${assets.kvantumRingo}/share/Kvantum/"$theme/$theme".svg \
            "$kvantum_dir/$theme/$theme.svg"
        done

        # どのテーマを使うかの指定。ファイルは初回だけ置き (seed-once)、
        # ほかのキーは Kvantum Manager での変更を尊重する。theme= だけは
        # 最後に呼ぶ ringo-appearance-apply が今の外観に合わせて書き換える。
        if [[ ! -e "$kvantum_dir/kvantum.kvconfig" ]]; then
          install -m 0644 ${assets.kvantumConfig} "$kvantum_dir/kvantum.kvconfig"
        fi

        # qt5ct / qt6ct も同様に初回だけ置く。以後は GUI から編集できる
        # (icon_theme= だけは ringo-appearance-apply が外観に合わせる)。
        local qtct
        for qtct in qt5ct qt6ct; do
          mkdir -p "$target_config/$qtct"
          if [[ ! -e "$target_config/$qtct/$qtct.conf" ]]; then
            install -m 0644 ${assets.qtctConfig} "$target_config/$qtct/$qtct.conf"
          fi
        done

        printf '%s\n' "$qt_stamp" > "$qt_stamp_file"
      }

      install_macos_qt_theme "$config_home"

      # Flatpak rewrites XDG_CONFIG_HOME and XDG_DATA_HOME to an application-
      # private directory.  Seed every existing app with both GTK generations
      # and the Fcitx client-side theme.  The per-app copies remain useful when
      # an app does not inherit the host XDG configuration mounts.
      flatpak_apps_home="$HOME/.var/app"
      macos_flatpak_stamp="gtk4-matugen-v1:${assets.gtk3RingoCss}:${assets.gtk4RingoCss}:${assets.fcitxClassicUiConfig}:${assets.fcitxRingoTheme}:${assets.kvantumRingo}:${assets.kvantumConfig}:${assets.qtctConfig}:${fontcfg.flatpakFontconfigTemplate}:''${data_home}"
      if [[ -d "$flatpak_apps_home" ]]; then
        shopt -s nullglob
        for app_dir in "$flatpak_apps_home"/*; do
          [[ -d "$app_dir" ]] || continue

          # 同じストアパス群がすでに同期済みなら、44 個以上のアプリディレクトリに対する
          # 大量のフォークを避けてスキップする（テーマや色設定の更新は末尾の
          # ringo-appearance-apply が毎回単一プロセスで反映する）。
          app_stamp_file="$app_dir/.nixos-macos-flatpak-stamp"
          existing_app_stamp=""
          if [[ -r "$app_stamp_file" ]]; then
            IFS= read -r existing_app_stamp < "$app_stamp_file" || true
          fi
          if [[ "$existing_app_stamp" == "$macos_flatpak_stamp" &&
                -e "$app_dir/config/fontconfig/conf.d/99-nixos-macos-fonts.conf" &&
                -e "$app_dir/config/gtk-3.0/gtk.css" &&
                -e "$app_dir/config/gtk-3.0/settings.ini" &&
                -e "$app_dir/config/gtk-4.0/gtk.css" &&
                -e "$app_dir/config/gtk-4.0/gtk4-ringo-base.css" &&
                -e "$app_dir/config/gtk-4.0/settings.ini" &&
                -e "$app_dir/config/fcitx5/conf/classicui.conf" &&
                -e "$app_dir/data/themes/Ringo-Light" &&
                -e "$app_dir/config/Kvantum/kvantum.kvconfig" ]]; then
            continue
          fi

          install_macos_flatpak_fontconfig "$app_dir"

          install_managed_gtk_css ${assets.gtk3RingoCss} "$app_dir/config/gtk-3.0"
          install_managed_gtk4_css ${assets.gtk4RingoCss} "$app_dir/config/gtk-4.0"
          set_macos_decoration_layout "$app_dir/config/gtk-3.0"
          set_macos_decoration_layout "$app_dir/config/gtk-4.0"
          sync_macos_gtk_settings "$app_dir/config/gtk-3.0"
          sync_macos_gtk_settings "$app_dir/config/gtk-4.0"

          app_fcitx_conf_dir="$app_dir/config/fcitx5/conf"
          app_fcitx_ui_conf="$app_fcitx_conf_dir/classicui.conf"
          mkdir -p "$app_fcitx_conf_dir"
          if [[ ! -e "$app_fcitx_ui_conf" ]]; then
            install -m 0644 ${assets.fcitxClassicUiConfig} "$app_fcitx_ui_conf"
          fi

          # fcitx5 のアプリ側の候補窓は Theme= のテーマしか読まないので、
          # ライトとダークの両方を置く (Theme= は ringo-appearance-apply が
          # 外観に合わせて書き換える)。中身はテーマのディレクトリにある
          # ファイルすべて (theme.conf が参照する画像はビルド時に確かめてある)。
          for fcitx_theme in ringo-glass ringo-glass-light; do
            app_theme_dir="$app_dir/data/fcitx5/themes/$fcitx_theme"
            mkdir -p "$app_theme_dir"
            for theme_file in ${assets.fcitxRingoTheme}/share/fcitx5/themes/"$fcitx_theme"/*; do
              install -m 0644 "$theme_file" "$app_theme_dir/"
            done
          done

          # GTK3 の外観ごとのテーマ (上の install_macos_theme_copy)。
          link_macos_gtk_themes "$app_dir/data/themes"

          # Kvantum のテーマ実体と設定。サンドボックス内の XDG_CONFIG_HOME は
          # ~/.var/app/<id>/config なので、ホスト側と同じ構造で置けばよい。
          # スタイルプラグイン本体は Flatpak 拡張として入れる必要があり、
          # そちらは desktop-backup/flatpak-qt-theme.sh が受け持つ。
          install_macos_qt_theme "$app_dir/config"

          printf '%s\n' "$macos_flatpak_stamp" > "$app_stamp_file"
        done
        shopt -u nullglob
      fi

      # Chrome's Cobalt launcher supports a persistent flags file.  Seed it
      # once so later user flags remain editable and are never overwritten.
      chrome_flatpak_config="$HOME/.var/app/com.google.Chrome/config"
      chrome_flatpak_flags="$chrome_flatpak_config/chrome-flags.conf"
      mkdir -p "$chrome_flatpak_config"
      if [[ ! -e "$chrome_flatpak_flags" ]]; then
        install -m 0644 ${assets.chromeFlatpakFlags} "$chrome_flatpak_flags"
      fi

      # Chrome normally paints its own Linux frame, bypassing GTK and Mutter's
      # WhiteSur traffic lights.  Switch existing profiles to the system frame
      # while Chrome is not running. Read NUL-delimited argv in one process.
      shopt -s nullglob
      chrome_profiles=( "$chrome_flatpak_config/google-chrome"/Profile\ */Preferences )
      shopt -u nullglob
      if [[ -f "$chrome_flatpak_config/google-chrome/Default/Preferences" ]]; then
        chrome_profiles+=( "$chrome_flatpak_config/google-chrome/Default/Preferences" )
      fi
      if (( ''${#chrome_profiles[@]} )) && \
          grep -zExq '/app/extra/(google/)?chrome' /proc/[0-9]*/cmdline 2>/dev/null; then
        echo "Chrome is running; deferring its system-frame preferences" >&2
      else
        for chrome_preferences in "''${chrome_profiles[@]}"; do
          [[ -f "$chrome_preferences" ]] || continue
          chrome_preferences_tmp="$(mktemp "''${chrome_preferences%/*}/.Preferences.XXXXXX")"
          if ! jq 'select(.browser.custom_chrome_frame != false) | .browser.custom_chrome_frame = false' \
              "$chrome_preferences" > "$chrome_preferences_tmp"; then
            rm -f "$chrome_preferences_tmp"
            echo "Could not update Chrome's system-frame preference" >&2
          elif [[ -s "$chrome_preferences_tmp" ]]; then
            chmod --reference="$chrome_preferences" "$chrome_preferences_tmp"
            mv -f "$chrome_preferences_tmp" "$chrome_preferences"
          else
            rm -f "$chrome_preferences_tmp"
          fi
        done
      fi

      if [[ -f "$data_home/applications/googlebook-os.desktop" &&
            ! -L "$data_home/applications/googlebook-os.desktop" &&
            -f "$data_home/icons/googlebook-os.png" ]] &&
          grep -Fxq 'Icon=/home/takeshi/.local/share/icons/googlebook-os.png' \
            "$data_home/applications/googlebook-os.desktop"; then
        sed -i 's|^Icon=/home/takeshi/\.local/share/icons/googlebook-os\.png$|Icon=googlebook-os|' \
          "$data_home/applications/googlebook-os.desktop"
      fi

      ${lib.getExe assets.normalizeAppIcons} \
        || echo "ringo-normalize-app-icons failed; fallback app icon sizes may vary" >&2

      # 外観 (ライト / ダーク) で変わる名前をファイルへ揃える
      # (desktop/ringo/docs/APPEARANCE.md §3): settings.ini の gtk-theme-name・
      # gtk-icon-theme-name と prefer-dark の除去、Kvantum の theme=、
      # qt5ct/qt6ct の icon_theme=、fcitx5 の Theme=、kdeglobals の配色。
      # ホストと ~/.var/app/*/config の両方が対象なので、上で種のファイルを
      # すべて置いてから呼ぶ。外観は上の dconf load の後の color-scheme から
      # 決まる (dconf load は color-scheme を書かない)。
      #
      # 補助スクリプトは問題があっても 0 で終わる作り。引数の誤りなど
      # 想定外の失敗でも、下の fcitx5 の読み直しまでは進める。
      # Note: appearanceApply call syncs accent too via MACOS_APPEARANCE_ACCENT_ASSETS.
      ${lib.getExe assets.appearanceApply} \
        || echo "ringo-appearance-apply failed; appearance names may be stale" >&2

      fcitx5-remote -r >/dev/null 2>&1 || true
      gdbus call --session \
        --dest org.fcitx.Fcitx5 \
        --object-path /controller \
        --method org.fcitx.Fcitx.Controller1.ReloadAddonConfig \
        classicui >/dev/null 2>&1 || true
    '';
  };
in
{
  inherit settingsFile applySettings;
}
