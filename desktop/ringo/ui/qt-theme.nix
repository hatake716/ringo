# desktop/qt-theme.nix — Qt アプリを WhiteSur 系の外観に揃える。
#
# GTK 側の外観は ./macos-theme.nix が持つ。このファイルは Qt だけを所有する。
# ./macos-theme.nix から import されるため、あちらを外せばこの層も一緒に消える
# (3 層構造の不変条件: macos-theme.nix を外せば素の GNOME に戻る)。
#
# 対象はホストの Qt アプリ (CopyQ / ark / QtScrcpy / radeon-profile)。
# Flatpak の Qt アプリはサンドボックス内の Qt を使うため別経路になる:
#   - スタイルの実体   … desktop-backup/flatpak-qt-theme.sh (Kvantum 拡張の導入)
#   - テーマの実体     … ./macos-theme.nix の applySettings が各私有 home へ配布
#
# なぜ platformTheme = "gnome" (QGnomePlatform) ではないか:
#   色は GTK に追従するが、ウィジェットの形状は Adwaita のままで、角丸・余白・
#   サイドバーの質感が macOS に寄らない。Kvantum + WhiteSur は形状ごと差し替え
#   られるため、CopyQ のウィンドウが素の Fusion に見える落差を消せる。

{ pkgs, ... }:

{
  qt.enable = true;
  # qt5ct と qt6ct の両方が入る。実際のスタイル指定は下の設定ファイル側でも
  # 行う (qt6 が QT_STYLE_OVERRIDE を無視する既知の問題があるため)。
  qt.platformTheme = "qt5ct";
  qt.style = "kvantum";

  environment.systemPackages = [
    # Kvantum テーマの実体。ディレクトリは share/Kvantum/WhiteSur/ 1 つで、
    # その中に WhiteSur (ライト) と WhiteSurDark (ダーク) の2組が入っている。
    # 両方を使う (desktop/ringo/docs/APPEARANCE.md §4)。Kvantum は自分のストアパスの
    # share しか探さないので、実際に読まれるのは ./macos/theme-assets.nix の
    # kvantumWhiteSur を ~/.config/Kvantum へ写したもの。どちらを使うかは
    # kvantum.kvconfig の theme= で、補助スクリプト ringo-appearance-apply が
    # 外観に合わせて書き換える (Qt アプリは起動し直すと反映される)。
    # 同じパッケージの share/color-schemes/WhiteSur{,Dark}.colors は、同じ
    # スクリプトが kdeglobals の配色に使う。
    pkgs.whitesur-kde
  ];
}
