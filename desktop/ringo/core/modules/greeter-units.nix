# desktop/ringo/core/modules/greeter-units.nix — ログイン画面ではユーザーセッションの常駐を動かさない。
#
# greetd の greeter ユーザーはシステムユーザーだが、将来グラフィック系ユニットや
# タイマーがシステムユーザーで実行されるのを防ぐため、graphical-session.target /
# timers.target を含むユーザーユニットには一律に ConditionUser=!@system を付ける。
#
# 条件は mkDefault で置く。ユニットが自前で同じキーを持つ場合 (外部 flake の
# モジュールなど) はそちらが優先され、値の衝突で評価が止まることはない。

{ lib, ... }:

let
  sessionOnlyConditions = {
    ConditionUser = "!@system";
  };
in
{
  options.systemd.user = {
    services = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule ({ config, ... }: {
        config.unitConfig = lib.mkIf (lib.elem "graphical-session.target" config.wantedBy)
          (lib.mapAttrs (_: lib.mkDefault) sessionOnlyConditions);
      }));
    };
    timers = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule ({ config, ... }: {
        config.unitConfig = lib.mkIf
          (lib.elem "timers.target" config.wantedBy || lib.elem "graphical-session.target" config.wantedBy)
          (lib.mapAttrs (_: lib.mkDefault) sessionOnlyConditions);
      }));
    };
  };
}
