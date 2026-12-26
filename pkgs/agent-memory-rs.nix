# このPCのエージェント (Claude Code / Codex / OpenCode / Antigravity) が記憶を共有するための道具 (Rust 版)。
# 本体バイナリは非 GTK クレート (desktop/ringo/apps/gtk-apps-rs/crates/agent-memory-cli) から提供される。
{
  lib,
  pkgs,
  localPackages,
  ...
}:

pkgs.stdenvNoCC.mkDerivation {
  pname = "agent-memory-rs";
  version = "0.1.0";
  dontUnpack = true;
  dontBuild = true;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    ln -s ${localPackages.gtk-apps-rs}/bin/agent-memory-bin "$out/bin/agent-memory"
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    # CLI / MCP / フックバイナリに GTK4 が動的リンクされていないことを検証する
    if ldd ${localPackages.gtk-apps-rs}/bin/agent-memory-bin | grep -q libgtk-4; then
      echo "agent-memory-bin must not link libgtk-4" >&2
      exit 1
    fi
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    "$out/bin/agent-memory" --version | grep -q "agent-memory 0.1.0"
    "$out/bin/agent-memory" save \
      --name nix-build-smoke \
      --description "Build check smoke note" \
      --project /tmp/smoke \
      --agent build-check \
      --body "Verification note for agent-memory Rust CLI"
    "$out/bin/agent-memory" search "Verification" | grep -q "shared:nix-build-smoke"
    "$out/bin/agent-memory" show shared:nix-build-smoke | grep -q "Verification note"
    "$out/bin/agent-memory" graph --json | grep -q '"nodes"'
    "$out/bin/agent-memory" export "$TMPDIR/export.json"
    test -f "$TMPDIR/export.json"
    grep -q '"agent-memory-export"' "$TMPDIR/export.json"
    AGENT_MEMORY_HOME="$TMPDIR/import-data" AGENT_MEMORY_CACHE="$TMPDIR/import-cache" \
      "$out/bin/agent-memory" import --dry-run "$TMPDIR/export.json"
    test ! -d "$TMPDIR/import-data/notes"
    AGENT_MEMORY_HOME="$TMPDIR/import-data" AGENT_MEMORY_CACHE="$TMPDIR/import-cache" \
      "$out/bin/agent-memory" import "$TMPDIR/export.json"
    AGENT_MEMORY_HOME="$TMPDIR/import-data" AGENT_MEMORY_CACHE="$TMPDIR/import-cache" \
      "$out/bin/agent-memory" search "Verification" | grep -q "shared:nix-build-smoke"
    # 再インポートの冪等性と --on-conflict rename を確認
    AGENT_MEMORY_HOME="$TMPDIR/import-data" AGENT_MEMORY_CACHE="$TMPDIR/import-cache" \
      "$out/bin/agent-memory" import "$TMPDIR/export.json" | grep -q "同一 1"
    AGENT_MEMORY_HOME="$TMPDIR/import-data" AGENT_MEMORY_CACHE="$TMPDIR/import-cache" \
      "$out/bin/agent-memory" save --name nix-build-smoke --description "Modified" --body "Different body"
    AGENT_MEMORY_HOME="$TMPDIR/import-data" AGENT_MEMORY_CACHE="$TMPDIR/import-cache" \
      "$out/bin/agent-memory" import --on-conflict rename "$TMPDIR/export.json" | grep -q "別名 1"
    test -f "$TMPDIR/import-data/notes/nix-build-smoke-imported.md"
    "$out/bin/agent-memory" forget nix-build-smoke --reason "smoke cleanup" --agent build-check
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' \
      | "$out/bin/agent-memory" mcp --agent build-check | grep -q memory_search
    printf '%s\n' '{"prompt":"short"}' \
      | "$out/bin/agent-memory" hook --agent claude
    runHook postInstallCheck
  '';

  meta = {
    description = "Share memory between Claude Code, Codex, OpenCode and Antigravity (Rust)";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "agent-memory";
  };
}
