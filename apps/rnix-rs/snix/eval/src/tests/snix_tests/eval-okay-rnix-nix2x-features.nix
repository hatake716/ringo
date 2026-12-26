let
  sri = builtins.convertHash {
    hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    hashAlgo = "sha256";
    toHashFormat = "sri";
  };
  nix32 = builtins.convertHash {
    hash = sri;
    toHashFormat = "nix32";
  };
  backToHex = builtins.convertHash {
    hash = "sha256:${nix32}";
    toHashFormat = "base16";
  };
  b64 = builtins.convertHash {
    hash = sri;
    toHashFormat = "base64";
  };
  double = x: x * 2;
  inc = x: x + 1;
in
{
  inherit sri nix32 backToHex b64;
  pipeRight = 5 |> double |> inc;
  pipeLeft = inc <| double <| 5;
  warnVal = builtins.warn "test warning" 42;
  traceVerboseVal = builtins.traceVerbose (throw "lazy") 99;
  breakVal = builtins.break 7;
  nixPathIsList = builtins.isList builtins.nixPath;
  hasScopedImport = builtins.isFunction builtins.scopedImport;
  hasFindFile = builtins.isFunction builtins.findFile;
  hasAddDrvOut = builtins.isFunction builtins.addDrvOutputDependencies;
  hasOutputOf = builtins.isFunction builtins.outputOf;
}
