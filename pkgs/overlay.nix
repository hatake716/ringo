# 上流の名前を置き換えず、専用の名前空間 (localPackages) を公開する。
# 互換性ワークアラウンド等の共通ロジックは pkgs/lib/mk-overlay.nix に一元化する。
import ./lib/mk-overlay.nix { }
