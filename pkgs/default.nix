# 独自パッケージの共通入口。通常のレシピはここへ列挙せず、直下の *.nix
# から発見する。必須引数を持つ builder / overlay の例外は更新ツールと共有する。
# localPackages を callPackage のスコープへ展開しないこと:
# qtscrcpy 等の上流属性と衝突させないため。
{ pkgs, extraPackages ? { } }:

let
  policy = builtins.fromJSON (builtins.readFile ./update-config.json);
  recipes = pkgs.lib.filterAttrs
    (name: type: type == "regular" && pkgs.lib.hasSuffix ".nix" name
      && !(builtins.hasAttr name policy.excludedRecipes))
    (builtins.readDir ./.);
in
pkgs.lib.mapAttrs'
  (file: _: pkgs.lib.nameValuePair
    (pkgs.lib.removeSuffix ".nix" file)
    (pkgs.callPackage (./. + "/${file}") { }))
  recipes
// extraPackages
