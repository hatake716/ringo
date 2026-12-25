{ upstreamPkgs, ... }:

upstreamPkgs.gamemode.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [
    ./patches/gamemode-client-lifecycle.patch
    ./patches/gamemode-ioprio.patch
  ];
})
