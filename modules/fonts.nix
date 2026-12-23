# modules/fonts.nix — システムの基本フォントと、Flatpak へのフォント橋渡し。
#
# macOS 風 UI 用の追加フォント (Geist / IBM Plex Sans JP)、fontconfig の
# 優先順位づけ、および文字の描かれ方 (アンチエイリアス・ヒンティング・
# stem darkening などのレンダリング設定) は ../desktop/ringo/default.nix が持つ。
# ここが持つのは「どのフォントを入れるか」まで。

{ config, pkgs, ... }:

{
  fonts.fontDir.enable = true;

  fonts.packages = with pkgs; [
    migu
    noto-fonts-cjk-sans
    noto-fonts-cjk-serif
    noto-fonts-color-emoji
    ipafont
    # 等幅フォント。Nerd Font のアイコンを含む Fira Mono
    # (desktop/ringo/default.nix が UI の等幅フォントとして指定している)。
    nerd-fonts.fira-mono
  ];

  # 明朝体の既定フォント。ゴシック体・等幅の既定は desktop/ringo/default.nix が
  # macOS 風の組み合わせ (Geist / IBM Plex Sans JP / Fira Mono) を設定する。
  fonts.fontconfig.defaultFonts.serif = [ "Noto Serif CJK JP" ];

  # Flatpak はホストの /usr/share/fonts を見に行くが NixOS には存在しない。
  # bindfs で実体を見せる (resolve-symlinks で nix store へのシンボリック
  # リンクを解決する — サンドボックス内から /nix/store は見えないため)。
  # macOS 外観用の /usr/share/{icons,themes} は desktop/ringo/default.nix が所有する。
  fileSystems."/usr/share/fonts" = {
    device = (pkgs.buildEnv {
      name = "system-fonts";
      paths = config.fonts.packages;
      pathsToLink = [ "/share/fonts" ];
      # X11 レガシーフォントの fonts.dir が衝突するため無視する。
      ignoreCollisions = true;
    }) + "/share/fonts";
    fsType = "fuse.bindfs";
    options = [ "ro" "resolve-symlinks" "x-gvfs-hide" ];
  };
  system.fsPackages = [ pkgs.bindfs ];
}
