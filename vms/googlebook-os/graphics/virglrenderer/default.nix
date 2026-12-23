{ virglrenderer }:

virglrenderer.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [
    ./egl-display-device.patch
    ./yv12.patch
  ];
})
