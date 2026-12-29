# AI 共有記憶マネージャー (Rust 版: desktop/ringo/apps/gtk-apps-rs/crates/agent-memory-manager)。
{
  pkgs,
  lib,
  localPackages,
  ...
}:

let
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "io.github.hatake716.AgentMemoryManager";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "AI 共有記憶";
    genericName = "Agent Memory Manager";
    comment = "Claude Code・Codex・OpenCode・Antigravity の共有記憶と各ツールの記憶を閲覧・編集";
    exec = "agent-memory-manager";
    icon = appId;
    categories = [
      "Utility"
      "Development"
    ];
    keywords = [
      "AI"
      "Agent"
      "Memory"
      "Claude"
      "Codex"
      "OpenCode"
      "Antigravity"
      "記憶"
      "共有ノート"
      "agent-memory"
    ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "agent-memory-manager-rs";
  version = "1.0.0";
  dontUnpack = true;

  nativeBuildInputs = [
    pkgs.wrapGAppsHook4
    pkgs.makeWrapper
    pkgs.desktop-file-utils
  ];

  buildInputs = [
    pkgs.adwaita-icon-theme
    pkgs.glib
    pkgs.gtk4
    pkgs.hicolor-icon-theme
    pkgs.libadwaita
    pkgs.librsvg
    pkgs.sqlite
  ];

  dontBuild = true;
  dontWrapGApps = true;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    install -Dm644 ${../desktop/ringo/apps/agent-memory-manager/icon.svg} \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"
    runHook postInstall
  '';

  postFixup = ''
    makeWrapper ${localPackages.gtk-apps-rs.apps.agent-memory-manager}/bin/agent-memory-manager-bin "$out/bin/agent-memory-manager" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --suffix PATH : ${
        lib.makeBinPath [
          localPackages.agent-memory-rs
          pkgs.git
          pkgs.gh
          pkgs.openssh
        ]
      } \
      "''${gappsWrapperArgs[@]}"
    ln -s agent-memory-manager "$out/bin/agent-memory-gui"
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ pkgs.xvfb-run ];
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/installcheck-home"
    mkdir -p "$HOME"
    "$out/bin/agent-memory-manager" --version
    xvfb-run -a env GDK_BACKEND=x11 GSK_RENDERER=cairo GTK_A11Y=none \
      "$out/bin/agent-memory-manager" --self-check
    "$out/bin/agent-memory-manager" --stats > /dev/null
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.agent-memory-manager.tests or { };
  };

  meta = {
    description = "Claude Code・Codex・OpenCode・Antigravity の共有記憶と各ツールの記憶を閲覧・編集するデスクトップアプリ (Rust)";
    license = lib.licenses.mit;
    mainProgram = "agent-memory-manager";
    platforms = lib.platforms.linux;
  };
}
