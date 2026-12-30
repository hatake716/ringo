# OpenAI Codex CLI (`codex`) — 公式 GitHub Releases プリビルド追従オーバーライド
{
  lib,
  stdenv,
  fetchurl,
  autoPatchelfHook,
  installShellFiles,
  versionCheckHook,
  zlib,
  upstreamPkgs,
  installShellCompletions ? stdenv.buildPlatform.canExecute stdenv.hostPlatform,
}:
let
  upstream = upstreamPkgs.codex;
  source = (builtins.fromJSON (builtins.readFile ./sources.json)).codex;
  shouldOverride =
    stdenv.hostPlatform.system == "x86_64-linux"
    && lib.versionOlder upstream.version source.version;

  prebuiltDrv = stdenv.mkDerivation {
    pname = "codex";
    inherit (source) version;

    src = fetchurl {
      inherit (source) url hash;
    };

    sourceRoot = ".";
    dontConfigure = true;
    dontBuild = true;
    dontStrip = true;
    strictDeps = true;

    nativeBuildInputs = [
      autoPatchelfHook
      installShellFiles
    ];

    buildInputs = [
      stdenv.cc.cc.lib
      zlib
    ];

    installPhase = ''
      runHook preInstall

      mkdir -p "$out"
      for item in bin codex-package.json codex-path codex-resources; do
        if [ -e "$item" ]; then
          cp -a "$item" "$out/"
        fi
      done
      chmod +x "$out"/bin/*
      if [ -x "$out/codex-resources/voice/bin/codex-voice-host" ]; then
        chmod +x "$out/codex-resources/voice/bin/codex-voice-host"
      fi
    ''
    + lib.optionalString installShellCompletions ''
      installShellCompletion --cmd codex \
        --bash <("$out/bin/codex" completion bash) \
        --fish <("$out/bin/codex" completion fish) \
        --zsh <("$out/bin/codex" completion zsh)
    ''
    + ''
      runHook postInstall
    '';

    preFixup = ''
      if [ -d "$out/codex-resources/voice/lib" ]; then
        addAutoPatchelfSearchPath "$out/codex-resources/voice/lib"
      fi
    '';

    doInstallCheck = true;
    nativeInstallCheckInputs = [ versionCheckHook ];
    postInstallCheck = ''
      test -x "$out/bin/codex-code-mode-host"
    '';

    meta = upstream.meta;
  };
in
if shouldOverride then
  prebuiltDrv // {
    prebuilt = prebuiltDrv;
    passthru = (prebuiltDrv.passthru or { }) // {
      prebuilt = prebuiltDrv;
    };
  }
else
  upstream // {
    prebuilt = prebuiltDrv;
    passthru = (upstream.passthru or { }) // {
      prebuilt = prebuiltDrv;
    };
  }
