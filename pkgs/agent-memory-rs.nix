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

  nativeBuildInputs = [ pkgs.makeWrapper ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    makeWrapper ${localPackages.gtk-apps-rs.apps.agent-memory-cli}/bin/agent-memory-bin "$out/bin/agent-memory" \
      --suffix PATH : ${
        lib.makeBinPath [
          pkgs.git
          pkgs.gh
          pkgs.openssh
        ]
      }
    runHook postInstall
  '';

  doInstallCheck = true;
  nativeInstallCheckInputs = [ pkgs.git ];
  installCheckPhase = ''
    runHook preInstallCheck
    # CLI / MCP / フックバイナリに GTK4 が動的リンクされていないことを検証する
    if ldd ${localPackages.gtk-apps-rs.apps.agent-memory-cli}/bin/agent-memory-bin | grep -q libgtk-4; then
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

    # GitHub バックアップ E2E スモーク (ローカル bare リモートに対して共有記憶＋ツール MD の自動同期・復元を検証)
    git init --bare -b main "$TMPDIR/remote.git" >/dev/null
    mkdir -p "$HOME/.claude/projects/-etc-nixos/memory" \
             "$HOME/.codex/memories_v2/extensions/ad_hoc/notes" \
             "$HOME/.gemini/antigravity/brain/conv-smoke"
    printf '# Claude Smoke\n\nContent\n' > "$HOME/.claude/projects/-etc-nixos/memory/tip.md"
    printf '# Codex Smoke\n\nContent\n' > "$HOME/.codex/memories_v2/extensions/ad_hoc/notes/tip.md"
    printf '# Antigravity Smoke\n\nContent\n' > "$HOME/.gemini/antigravity/brain/conv-smoke/plan.md"

    "$out/bin/agent-memory" github setup --repo "$TMPDIR/remote.git" --branch main >/dev/null
    git --git-dir="$TMPDIR/remote.git" ls-tree -r --name-only main | grep -q "shared/notes/nix-build-smoke.md"
    git --git-dir="$TMPDIR/remote.git" ls-tree -r --name-only main | grep -q "tools/claude/-etc-nixos/memory/tip.md"
    git --git-dir="$TMPDIR/remote.git" ls-tree -r --name-only main | grep -q "tools/codex/memories_v2/extensions/ad_hoc/notes/tip.md"
    git --git-dir="$TMPDIR/remote.git" ls-tree -r --name-only main | grep -q "tools/antigravity/antigravity/brain/conv-smoke/plan.md"
    CNT1=$(git --git-dir="$TMPDIR/remote.git" rev-list --count main)

    AGENT_MEMORY_SYNC_BACKUP=1 "$out/bin/agent-memory" save \
      --name nix-build-auto \
      --description "Auto backup trigger check" \
      --project /tmp/smoke \
      --agent build-check \
      --body "Triggered automatically on save"
    CNT2=$(git --git-dir="$TMPDIR/remote.git" rev-list --count main)
    test "$CNT2" -gt "$CNT1"
    git --git-dir="$TMPDIR/remote.git" ls-tree -r --name-only main | grep -q "shared/notes/nix-build-auto.md"

    mkdir -p "$TMPDIR/restore-home"
    AGENT_MEMORY_HOME="$TMPDIR/restore-data" \
    AGENT_MEMORY_CACHE="$TMPDIR/restore-cache" \
    AGENT_MEMORY_SOURCES_HOME="$TMPDIR/restore-home" \
      "$out/bin/agent-memory" github setup --repo "$TMPDIR/remote.git" --branch main --no-sync >/dev/null
    AGENT_MEMORY_HOME="$TMPDIR/restore-data" \
    AGENT_MEMORY_CACHE="$TMPDIR/restore-cache" \
    AGENT_MEMORY_SOURCES_HOME="$TMPDIR/restore-home" \
      "$out/bin/agent-memory" github restore >/dev/null
    test -f "$TMPDIR/restore-data/notes/nix-build-auto.md"
    test -f "$TMPDIR/restore-home/.claude/projects/-etc-nixos/memory/tip.md"
    test -f "$TMPDIR/restore-home/.codex/memories_v2/extensions/ad_hoc/notes/tip.md"
    test -f "$TMPDIR/restore-home/.gemini/antigravity/brain/conv-smoke/plan.md"
    "$out/bin/agent-memory" github status --json | grep -q '"enabled": true'

    # --- storage / source / import-agents E2E smoke tests ---
    "$out/bin/agent-memory" storage show --json | grep -q '"is_custom": false'
    "$out/bin/agent-memory" storage set-dir "$TMPDIR/custom-mem-data" --mode move
    test -f "$TMPDIR/custom-mem-data/notes/nix-build-smoke.md"
    test -f "$HOME/.config/agent-memory/github-watcher.enabled"
    "$out/bin/agent-memory" storage show --json | grep -q '"is_custom": true'
    "$out/bin/agent-memory" search "Verification" --json | grep -q 'shared:nix-build-smoke'
    "$out/bin/agent-memory" storage reset-dir --mode move
    "$out/bin/agent-memory" storage show --json | grep -q '"is_custom": false'
    "$out/bin/agent-memory" search "Verification" --json | grep -q 'shared:nix-build-smoke'

    mkdir -p "$TMPDIR/ext-md"
    printf '# External Architecture Note\n\nRingo custom external memory smoke doc.\n' > "$TMPDIR/ext-md/ext-arch.md"
    EXT_ADD_JSON=$("$out/bin/agent-memory" source add "$TMPDIR/ext-md" --label "External Docs" --json)
    EXT_SRC_ID=$(printf '%s\n' "$EXT_ADD_JSON" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)
    test -n "$EXT_SRC_ID"
    "$out/bin/agent-memory" source list --json | grep -q 'External Docs'
    "$out/bin/agent-memory" search "Ringo custom external memory smoke" --source external --json | grep -q 'external:'
    "$out/bin/agent-memory" source disable "$EXT_SRC_ID"
    "$out/bin/agent-memory" source enable "$EXT_SRC_ID"
    "$out/bin/agent-memory" source remove "$EXT_SRC_ID"
    rm -rf "$TMPDIR/ext-md"

    mkdir -p "$HOME/.claude/projects/smoke-proj/memory"
    printf -- '---\nname: Claude Smoke Memory\ndescription: Smoke test memory from Claude\ntype: project\n---\n\nClaude project smoke fact for import-agents.\n' \
      > "$HOME/.claude/projects/smoke-proj/memory/claude-smoke.md"
    IMPORT_DRY=$("$out/bin/agent-memory" import-agents --dry-run --source claude --json)
    printf '%s' "$IMPORT_DRY" | grep -q '"dry_run": true'
    printf '%s' "$IMPORT_DRY" | grep -q '"added": 2'
    "$out/bin/agent-memory" import-agents --source claude --json | grep -q '"added": 2'
    "$out/bin/agent-memory" search "Claude project smoke fact" --json | grep -q 'shared:'
    IMPORT_AGAIN=$("$out/bin/agent-memory" import-agents --source claude --json)
    printf '%s' "$IMPORT_AGAIN" | grep -q '"added": 0'
    printf '%s' "$IMPORT_AGAIN" | grep -q '"unchanged": 2'
    rm -rf "$HOME/.claude/projects/smoke-proj"

    "$out/bin/agent-memory" forget nix-build-smoke --reason "smoke cleanup" --agent build-check
    "$out/bin/agent-memory" forget nix-build-auto --reason "smoke cleanup" --agent build-check
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' \
      | "$out/bin/agent-memory" mcp --agent build-check | grep -q memory_search
    printf '%s\n' '{"prompt":"short"}' \
      | "$out/bin/agent-memory" hook --agent claude
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.agent-memory-cli.tests or { };
  };

  meta = {
    description = "Share memory between Claude Code, Codex, OpenCode and Antigravity (Rust)";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "agent-memory";
  };
}
