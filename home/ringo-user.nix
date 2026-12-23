# home/ringo-user.nix — Ringo インストールメディアで作成されたユーザー向け汎用 Home Manager 設定。
#
# 汎用ユーザー向けに fish / fastfetch / 言語設定読み込み / Fcitx5 / Flatpak (user) の
# 構成を提供しつつ、個人の Git 名前・メールアドレスは埋め込まない。
#
# モジュール引数 (imports の無限再帰) を避けるため、{ userName, includeFlatpak } を
# 外側のカリー化引数で受け取る。

{ userName, includeFlatpak ? true }:
{ nix-flatpak, osConfig, lib, ... }:

{
  imports = lib.optionals includeFlatpak [ nix-flatpak.homeManagerModules.nix-flatpak ];

  home.username = userName;
  home.homeDirectory = "/home/${userName}";
  home.stateVersion = "25.05";
  home.enableNixpkgsReleaseCheck = false;

  programs.git = {
    enable = true;
    settings = {
      "credential \"https://github.com\"".helper = "!gh auth git-credential";
      "credential \"https://gist.github.com\"".helper = "!gh auth git-credential";
    };
  };

  programs.fish = {
    enable = true;

    interactiveShellInit = ''
      fastfetch
    '';

    shellInit = ''
      # システム設定で保存されたユーザー言語設定を読み込む。
      set -l _ringo_locale_env "$HOME/.config/environment.d/90-ringo-locale.conf"
      if set -q XDG_CONFIG_HOME
        set _ringo_locale_env "$XDG_CONFIG_HOME/environment.d/90-ringo-locale.conf"
      end
      if test -r "$_ringo_locale_env"
        for _line in (cat "$_ringo_locale_env")
          set -l _trimmed (string trim -- "$_line")
          if test -z "$_trimmed"; or string match -q '#*' -- "$_trimmed"
            continue
          end
          set -l _kv (string split -m 1 '=' -- "$_trimmed")
          if test (count $_kv) -eq 2
            set -l _k (string trim -- "$_kv[1]")
            set -l _v (string trim -c "\"'" -- (string trim -- "$_kv[2]"))
            if string match -qr '^(LANG|LANGUAGE|LC_[A-Z_]+)$' -- "$_k"
              set -gx "$_k" "$_v"
            end
          end
        end
      end
    '';
  };

  home.sessionVariables =
    (lib.getAttrs [ "GTK_IM_MODULE" "QT_IM_MODULE" ] osConfig.environment.sessionVariables)
    // { inherit (osConfig.environment.variables) XMODIFIERS; };
}
