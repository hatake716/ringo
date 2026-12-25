{ upstreamPkgs, ... }:

upstreamPkgs.sunshine.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [
    ./patches/sunshine-repair-duplicate-client-certificates.patch
  ];
})
