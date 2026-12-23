# configuration.nix — システムの入口。モジュール読み込みとユーザーアカウントのみ。

{ config, lib, pkgs, ringoInstall, ... }:

let
  primaryUser = ringoInstall.userName;
  dockerGroup = lib.optionals
    (config.ringo.spMode.features.virtualisation && config.ringo.spMode.settings.virtualisation.dockerEnable)
    [ "docker" ];
  gamemodeGroup = lib.optionals
    (config.ringo.spMode.features.steamGaming && config.ringo.spMode.settings.steamGaming.gamemodeEnable)
    [ "gamemode" ];
in
{
  imports = [
    ./hardware-configuration.nix
    ./modules
    ./desktop
  ];

  # Ringo の既定プロファイルは RAM 8 GB / Intel 第 8 世代 / Wi-Fi 搭載ノート PC 向け。
  # このメイン PC のフル構成は profiles/ringo-sp.nix (flake #ringo-sp / #nixos) で有効化する。
  ringo.spMode.enable = lib.mkDefault false;

  ## ---- ユーザーアカウント --------------------------------------------------

  users.users = {
    ${primaryUser} = {
      isNormalUser = true;
      description = primaryUser;
      # wheel = sudo 可 (ユーザー = 管理者時のみ付与)、networkmanager = ネットワーク設定の変更可、
      # docker = sudo なしで Docker デーモンを操作可 (実質 root 相当の権限のため管理者側のみ)、
      # gamemode = GameMode の polkit ヘルパーでゲーム中の CPU ガバナーを設定。
      extraGroups =
        lib.optionals ringoInstall.userIsAdmin ([ "wheel" ] ++ dockerGroup)
        ++ [ "networkmanager" ]
        ++ gamemodeGroup;
      shell = pkgs.fish;
    };
  } // lib.optionalAttrs ringoInstall.separateAdminUser {
    ${ringoInstall.adminName} = {
      isNormalUser = true;
      description = "${ringoInstall.adminName} (Administrator)";
      extraGroups = [ "wheel" "networkmanager" ] ++ dockerGroup;
      shell = pkgs.fish;
    };
  };
  users.defaultUserShell = pkgs.fish;
  programs.fish.enable = true;

  # OS 名称を「Ringo」とする。バージョン番号・コードネーム・ビルド ID は
  # NixOS (nixpkgs) の release / codeName / version に自動追従する。
  # ID_LIKE="nixos" は version.nix により自動付与されるため互換性を維持する。
  system.nixos = {
    distroName = "Ringo";
    distroId = "ringo";
    vendorName = "Ringo";
    vendorId = "ringo";
    extraOSReleaseArgs = {
      LOGO = "ringo";
      ANSI_COLOR = "0;38;2;10;132;255";
    };
  };

  # インストールメディアから導入した機体ではオフライン導入時の NixOS HTML マニュアル
  # (nixos-manual-html / pandoc) 再生成を避けるため無効化する (man ページは維持)。
  documentation.nixos.enable = lib.mkIf ringoInstall.isInstalledHost (lib.mkDefault false);

  # 最初にインストールした NixOS のリリース。ステートフルなデータの互換性を
  # 保つための値なので、リリースノートを読まずに新しい値へ上げないこと。
  system.stateVersion = "25.05";
}
