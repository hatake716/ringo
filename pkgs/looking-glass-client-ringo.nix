{ upstreamPkgs, ... }:

upstreamPkgs.looking-glass-client.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [
    ./patches/looking-glass-shift-escape.patch
  ];
  postPatch = (old.postPatch or "") + ''
    cp ${./patches/looking-glass-escape-chord.h} src/escape_chord.h
    ${upstreamPkgs.python3}/bin/python3 ${../tests/check_looking_glass_handlers.py} src/app.c src/escape_chord.h
    # Windows 側のアプリがまだ動いていない間に出る案内の箱 (Host Application
    # Not Running と SPICE の操作案内) を出さない。VM の起動直後は毎回この状態を
    # 通り、数秒で消える案内が起動のたびに出ていた。待つ間は SPICE の画面が映る。
    # 版の不一致の警告は残す。上流の書き方が変わったらビルドを止める。
    substituteInPlace src/main.c --replace-fail 'if (waitCount == 30)' 'if (false)'
  '';
  # 起動中の窓 (app_id は looking-glass-client) を Dock で Windows 11 の
  # ランチャーへ結び付ける。本体の .desktop も同じ StartupWMClass を名乗ると
  # GNOME Shell は ID の一致する本体側を取るので、本体側の宣言を外す。
  postInstall = (old.postInstall or "") + ''
    desktop=$out/share/applications/looking-glass-client.desktop
    grep -qx 'StartupWMClass=looking-glass-client' "$desktop"
    sed -i '/^StartupWMClass=/d' "$desktop"
  '';
})
