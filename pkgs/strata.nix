# Desktop and user-service integration for locally installed Strata Qwen4 / Muse-Glimmer models.
{ pkgs, lib, ... }:

let
  runtime = pkgs.localPackages.strata-runtime;
  agent = pkgs.localPackages.strata-agent;
  source = pkgs.localPackages.strata-src;
  strataRs = pkgs.localPackages.strata-rs.crates.strata-cli;
  # nixpkgs wraps @playwright/mcp with every Playwright browser (2.3 GiB). Strata
  # passes its own Chromium below, so keep only the MCP server (0.0.83: the same
  # 24 tools as the 0.0.80 once bundled in the app, plus browser_emulate_media).
  playwrightMcp = pkgs.playwright-mcp.overrideAttrs (_: {
    postInstall = ''
      wrapProgram $out/bin/playwright-mcp \
        --set-default PLAYWRIGHT_MCP_BROWSER chromium \
        --run 'if [ -z "$PLAYWRIGHT_MCP_USER_DATA_DIR" ]; then export PLAYWRIGHT_MCP_ISOLATED=1; fi'
    '';
  });
  browserMcp = pkgs.writeShellApplication {
    name = "strata-browser-mcp";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      strata_browser_output="''${XDG_DATA_HOME:-$HOME/.local/share}/strata/browser-output"
      mkdir -p "$strata_browser_output"
      chmod 700 "$strata_browser_output"
      exec ${playwrightMcp}/bin/playwright-mcp \
        --browser chromium --isolated --headless --sandbox \
        --executable-path ${pkgs.chromium}/bin/chromium \
        --output-dir "$strata_browser_output" "$@"
    '';
  };

  opencodeRenderConfig = pkgs.runCommand "opencode-render-config" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "opencode-render-config";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${strataRs}/bin/opencode-render-config "$out/bin/opencode-render-config" \
      --set-default STRATA_OPENCODE_TEMPLATE "${../docs/opencode-migration/files/opencode.template.json}"
  '';

  webAssets = pkgs.runCommand "strata-history-assets" { } ''
    mkdir -p "$out"
    cp ${./strata-support/chat-history.py} "$out/chat-history.py"
    cp ${./strata-support/chat-history.js} "$out/chat-history.js"
    cp ${./strata-support/chat-history.css} "$out/chat-history.css"
    cp ${./strata-support/system-profile.py} "$out/system-profile.py"
    cp ${./strata-support/system-profile.js} "$out/system-profile.js"
    cp ${./strata-support/system-profile.css} "$out/system-profile.css"
    cp ${./strata-support/mcp-rounds.py} "$out/mcp-rounds.py"
    cp ${./strata-support/context-compaction.py} "$out/context-compaction.py"
    cp ${./strata-support/native_tokenizer.py} "$out/native_tokenizer.py"
    cp ${./strata-support/context-integration.py} "$out/context-integration.py"
    cp ${./strata-support/context-compaction.js} "$out/context-compaction.js"
    cp ${./strata-support/context-compaction.css} "$out/context-compaction.css"
    cp ${./strata-support/workspace.py} "$out/workspace.py"
    cp ${./strata-support/workspace.js} "$out/workspace.js"
    cp ${./strata-support/workspace.css} "$out/workspace.css"
    cp ${./strata-support/model-switching.py} "$out/model-switching.py"
    cp ${./strata-support/gpu-telemetry.py} "$out/gpu-telemetry.py"
    cp ${./strata-support/helper-topology.py} "$out/helper-topology.py"
    cp ${./strata-support/win11-topology.py} "$out/win11-topology.py"
    cp ${./strata-support/model-switching.js} "$out/model-switching.js"
    cp ${./strata-support/model-switching.css} "$out/model-switching.css"
    cp ${./strata-support/mobile.css} "$out/mobile.css"
    cp ${./strata-support/mobile.js} "$out/mobile.js"
    cp ${./strata-support/desktop-compat.py} "$out/desktop-compat.py"
    cp ${./strata-support/browser-tools.py} "$out/browser-tools.py"
    cp ${./strata-support/desktop-compat.js} "$out/desktop-compat.js"
    cp ${./strata-support/data-transfer.js} "$out/data-transfer.js"
  '';
  webLauncher = pkgs.writeText "strata-web-launch.py"
    (lib.replaceStrings [ "@assets@" ] [ "${webAssets}" ]
      (builtins.readFile ./strata-support/web-launch.py));
  server = pkgs.runCommand "strata-server" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "strata-server";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${strataRs}/bin/strata-server "$out/bin/strata-server" \
      --set STRATA_RUNTIME_BIN "${runtime}/bin/strata-runtime" \
      --set STRATA_WEB_LAUNCHER "${webLauncher}" \
      --set STRATA_TOKENIZER_LIB "${pkgs.localPackages.strata-tokenizer}/lib/libstrata_tokenizer.so" \
      --set STRATA_BROWSER_MCP_BIN "${browserMcp}/bin/strata-browser-mcp" \
      --prefix PATH : "${lib.makeBinPath [ agent browserMcp pkgs.nodejs_24 pkgs.xdg-user-dirs ]}"
  '';
  releaseForWin11 = pkgs.runCommand "strata-release-for-win11" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "strata-release-for-win11";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${strataRs}/bin/strata-release-for-win11 "$out/bin/strata-release-for-win11" \
      --prefix PATH : "${lib.makeBinPath [ pkgs.systemd ]}"
  '';
  setup = pkgs.runCommand "strata-setup" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "strata-setup";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${strataRs}/bin/strata-setup "$out/bin/strata-setup" \
      --set STRATA_RUNTIME_BIN "${runtime}/bin/strata-runtime" \
      --prefix PATH : "${lib.makeBinPath [ pkgs.bash pkgs.coreutils pkgs.localPackages.rnix ]}"
  '';
  command = pkgs.runCommand "strata" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "strata";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${strataRs}/bin/strata "$out/bin/strata" \
      --set STRATA_SOURCE_VERSION "${source.version}" \
      --set STRATA_ENGINE_VERSION "${source.engineVersion}" \
      --set STRATA_RUNTIME_BIN "${runtime}/bin/strata-runtime" \
      --set STRATA_WORKSPACE_BIN "${agent}/bin/strata-agent-workspace" \
      --prefix PATH : "${lib.makeBinPath [ pkgs.coreutils pkgs.libnotify pkgs.systemd pkgs.xdg-utils agent runtime ]}"
  '';
  service = pkgs.writeText "strata.service" ''
    [Unit]
    Description=Strata local AI server
    StartLimitIntervalSec=300
    StartLimitBurst=2

    [Service]
    Type=simple
    ExecStartPre=-/run/wrappers/bin/sudo -n /run/current-system/sw/bin/gpu-perf-mode compute
    ExecStart=${server}/bin/strata-server
    ExecStopPost=-/run/wrappers/bin/sudo -n /run/current-system/sw/bin/gpu-perf-mode idle
    Restart=on-failure
    RestartSec=10
    KillMode=mixed
    TimeoutStopSec=120
    Nice=5
    # Bound the installed models' host weights and transient loading buffers.
    # This host also runs a desktop and browsers: preserve their working RAM.
    MemoryAccounting=yes
    MemoryHigh=42G
    MemoryMax=44G
    MemorySwapMax=0
    # resident expert RAM の pin を許可する。user service は継承した hard limit を
    # 超えて上げられず、親 user manager の上限も確認する。OS の mlock と GPU 登録の
    # 成功は別なので起動ログを確認する。
    LimitMEMLOCK=infinity
    EnvironmentFile=-%h/.config/strata/lan.env
  '';
in
pkgs.symlinkJoin {
  name = "strata-desktop";
  paths = [ runtime agent browserMcp server releaseForWin11 setup command opencodeRenderConfig ];
  postBuild = ''
    # Notification icon of the `strata` command.
    install -Dm644 ${./strata-support/strata.svg} "$out/share/icons/hicolor/scalable/apps/strata.svg"
    # NixOS systemd.packages imports lib/systemd/user; the current desktop
    # session also discovers share/systemd/user through the user's profile.
    install -Dm644 ${service} "$out/lib/systemd/user/strata.service"
    mkdir -p "$out/share/systemd/user"
    ln -s ../../../lib/systemd/user/strata.service "$out/share/systemd/user/strata.service"
  '';
  passthru = { inherit runtime agent browserMcp playwrightMcp server setup command service webAssets webLauncher source opencodeRenderConfig; };
  meta = {
    description = "Strata local AI server (Qwen4-35B-A3B & Muse-Glimmer-1.5-30B AMD ROCm HIP) and Rust CLI";
    homepage = "https://github.com/Niko1221/Strata";
    platforms = [ "x86_64-linux" ];
    mainProgram = "strata";
  };
}
