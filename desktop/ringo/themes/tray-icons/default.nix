# メニューバーのトレイ (appindicator) に出す記号。
#
# 絵は <名前>-dark.svg として手で描いてある (暗いバーに #f5f5f7 の線)。
# 2026-09-27 のライトモードから、ビルド時に ringo-build-tool symbolize で塗りだけの
# <名前>-symbolic.svg へ作り替え、それだけを入れる。St は -symbolic.svg を
# #panel の文字色 (と warning-color) で塗り直すので、記号は壁紙の明るさで
# 白にも黒にもなり (desktop/APPEARANCE.md 5 節)、custom-icons の値を実行中に
# 書き換える必要が無い。元の -dark.svg は入れない。dconf が古い名前を
# 指したまま残ると明るいバーで白いまま沈むので、名前の取り違えは
# desktop/macos/apps.nix の macosTrayIcon が評価の時点で止める。
{
  lib,
  stdenvNoCC,
  gnome-shell,
  librsvg,
  localPackages,
}:

let
  # 元の絵の名前から出来上がりの名前を決める。apps.nix の macosTrayIcon が
  # 渡された名前をこれと突き合わせる (passthru.iconNames)。
  sources = lib.filter (lib.hasSuffix "-dark.svg") (lib.attrNames (builtins.readDir ./.));
  iconNames = map (file: "${lib.removeSuffix "-dark.svg" file}-symbolic") sources;
in
stdenvNoCC.mkDerivation {
  pname = "macos-tray-icons";
  version = "2.0";

  src = ./.;
  nativeBuildInputs = [
    librsvg
    localPackages.ringo-tools-rs
  ];

  dontConfigure = true;

  buildPhase = ''
    runHook preBuild

    # このパッケージの作りは St の塗り直しの 3 つの前提に乗っている。
    # 名前が -symbolic.svg で終わるファイルだけを塗り直すこと
    # (st-icon-theme.c:1240-1245)、塗るのは rect,path,ellipse,circle,polygon
    # の fill だけで .warning は warning-color で塗ること (3836-3857)。
    # ringo-build-tool symbolize の compare も同じ CSS を真似ている。上流で変わっても
    # 記号の色がおかしくなるだけでエラーは出ないので、今の gnome-shell の
    # ソースで確かめてから作る (2026-09-27)。
    tar -xJOf ${gnome-shell.src} --wildcards '*/src/st/st-icon-theme.c' > "$TMPDIR/st-icon-theme.c"
    for needle in \
        'g_str_has_suffix (icon_name, "-symbolic.svg")' \
        '"    rect,path,ellipse,circle,polygon {\n"' \
        '"    .warning {\n"'; do
      grep -Fq "$needle" "$TMPDIR/st-icon-theme.c" \
        || { echo "gnome-shell ${gnome-shell.version} の st-icon-theme.c に $needle が無い" >&2; exit 1; }
    done

    # Render every source at the exact logical tray size.  Besides catching
    # malformed SVG, this protects the deliberately tight 16 px geometry from
    # accidentally depending on unsupported SVG features.
    for icon in *.svg; do
      rsvg-convert --width 16 --height 16 "$icon" > /dev/null
    done

    # 作り替えたうえで、St の塗り直しを真似て暗い記号の色で描き、元の絵と
    # 見比べる (ダークの見た目が変わっていないこと)。平均の差は正しい
    # ものが 0.8 以下。2026-09-27 に壊して確かめた値: 線の近似が粗い
    # (拡大せずに輪郭化) と 2.9、注意の点の縁取りを抜き損ねると 2.0 で、
    # どちらも閾値 1.0 で落ちる。
    mkdir symbolic
    for icon in *-dark.svg; do
      symbolic="symbolic/''${icon%-dark.svg}-symbolic.svg"
      ringo-build-tool symbolize convert "$icon" "$symbolic"
      ringo-build-tool symbolize compare "$icon" "$symbolic"
    done

    # 出来上がりが名前の一覧と一致すること (apps.nix が名前で指す)。
    for name in ${lib.escapeShellArgs iconNames}; do
      test -f "symbolic/$name.svg" || { echo "$name.svg が出来ていない" >&2; exit 1; }
    done
    test "$(ls symbolic | wc -l)" -eq ${toString (builtins.length iconNames)} \
      || { echo "symbolic/ に一覧に無いファイルがある" >&2; exit 1; }

    # St の塗り直しは fill だけを上書きする。線が残ると明るいバーでも白い
    # ままになり、fill="none" の形は文字色の塊になる。
    if grep -l 'stroke' symbolic/*.svg; then
      echo "線 (stroke) が残っている" >&2
      exit 1
    fi
    if grep -l 'fill="none"' symbolic/*.svg; then
      echo 'fill="none" が残っている' >&2
      exit 1
    fi
    # 塗り直しの対象は rect/path/ellipse/circle/polygon だけ
    # (st-icon-theme.c:3836-3857)。line や polyline は元の色のまま残る。
    # 出来上がりは path だけのはずなので、ほかの要素が出たら止める。
    elements=$(grep -ohE '<[a-zA-Z][a-zA-Z0-9:]*' symbolic/*.svg | sort -u | tr '\n' ' ')
    if [ "$elements" != "<defs <g <path <svg " ]; then
      echo "想定外の要素: $elements" >&2
      exit 1
    fi
    # 注意・同期の印は warning-color で塗らせる。通常の記号には色を持たせない。
    for icon in symbolic/*-attention-symbolic.svg symbolic/*-sync-symbolic.svg; do
      grep -Fq 'class="warning"' "$icon" || { echo "$icon に class=\"warning\" が無い" >&2; exit 1; }
    done
    for icon in symbolic/*.svg; do
      case "$icon" in
        *-attention-symbolic.svg | *-sync-symbolic.svg) ;;
        *)
          if grep -Fq 'class="warning"' "$icon"; then
            echo "$icon は通常の記号なのに class=\"warning\" がある" >&2
            exit 1
          fi
          ;;
      esac
    done

    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall

    icon_dir="$out/share/icons/hicolor/scalable/status"
    mkdir -p "$icon_dir"
    install -m 0644 symbolic/*.svg "$icon_dir/"

    runHook postInstall
  '';

  passthru = { inherit iconNames; };

  meta = {
    description = "Optically aligned macOS-style symbolic StatusNotifier icons that follow the menu-bar glyph colour";
    license = lib.licenses.mit;
    platforms = lib.platforms.all;
  };
}
