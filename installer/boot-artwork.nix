# installer/boot-artwork.nix — Ringo OS インストールメディア専用の起動画面・ブートローダー資産。
#
# - UEFI GRUB2 テーマ (`grubTheme`)・EFI スプラッシュ (`efiSplashImage`)
# - Legacy BIOS ISOLINUX スプラッシュ (`biosSplashImage`)・ダーク配色 (`syslinuxTheme`)
# - インストーラー専用 Plymouth テーマ (`plymouthTheme`)
#
# 公式 SSOT (`desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt`) と
# Ringo ダークプリズム配色 (#0d1a2a + #29ffe3 / #19d1ff / #0a84ff / #5b76ff / #8966ff) から
# ビルド時に決定論的に SVG -> PNG / PF2 を生成する。

{ pkgs }:

let
  emblemGrid = ../desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt;
  plymouthSrc = ../desktop/ringo/themes/plymouth-ringo;

  fontsConf = pkgs.makeFontsConf {
    fontDirectories = [
      pkgs.geist-font
      pkgs.dejavu_fonts
    ];
  };

  genSvgScript = pkgs.writeText "gen-ringo-boot-svgs.py" ''
    import pathlib
    import sys

    grid_path = pathlib.Path(sys.argv[1])
    out_dir = pathlib.Path(sys.argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)

    grid = [line.rstrip("\n") for line in grid_path.read_text().splitlines() if line.strip()]
    rows = len(grid)
    cols = max(len(r) for r in grid)

    ACCENT = {
        "0": "#29ffe3",  # Aqua Teal
        "1": "#19d1ff",  # Sky Cyan
        "2": "#0a84ff",  # Ringo Electric Blue
        "3": "#5b76ff",  # Indigo
        "4": "#8966ff",  # Violet
    }
    SPECULAR = {
        "A": "#6dffec",
        "B": "#63e0ff",
        "C": "#58abff",
        "D": "#8fa2ff",
        "E": "#af97ff",
    }
    PALETTE = {**ACCENT, **SPECULAR}


    def emblem_rects(x0, y0, cell, gap=0.0, rx=None, mono_fill=None, opacity=1.0):
        if rx is None:
            rx = max(0.4, cell * 0.22)
        parts = []
        size = cell - gap
        op_attr = f' fill-opacity="{opacity:.3f}"' if opacity < 0.999 else ""
        for r, line in enumerate(grid):
            for c, ch in enumerate(line):
                if ch not in PALETTE:
                    continue
                fill = mono_fill if mono_fill else PALETTE[ch]
                px = x0 + c * cell + gap * 0.5
                py = y0 + r * cell + gap * 0.5
                parts.append(
                    f'<rect x="{px:.2f}" y="{py:.2f}" width="{size:.2f}" height="{size:.2f}" '
                    f'rx="{rx:.2f}" fill="{fill}"{op_attr}/>'
                )
        return "\n    ".join(parts)


    def write_svg(name, content):
        (out_dir / name).write_text(content, encoding="utf-8")


    # 1. UEFI GRUB2 Header Logo (460x128) — dead-centered 5-color Ringo prism emblem + "Ringo OS" wordmark.
    logo_emblem = emblem_rects(x0=18, y0=14, cell=4.9, gap=0.45, rx=1.15)
    write_svg(
        "logo.svg",
        f"""<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="460" height="128" viewBox="0 0 460 128">
      <defs>
        <linearGradient id="osGrad" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="50%" stop-color="#19d1ff"/>
          <stop offset="100%" stop-color="#5b76ff"/>
        </linearGradient>
        <radialGradient id="emblemGlow" cx="50%" cy="50%" r="50%">
          <stop offset="0%" stop-color="#0a84ff" stop-opacity="0.34"/>
          <stop offset="65%" stop-color="#29ffe3" stop-opacity="0.10"/>
          <stop offset="100%" stop-color="#0d1a2a" stop-opacity="0.0"/>
        </radialGradient>
        <linearGradient id="accentRule" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="35%" stop-color="#19d1ff"/>
          <stop offset="68%" stop-color="#0a84ff"/>
          <stop offset="100%" stop-color="#8966ff"/>
        </linearGradient>
      </defs>
      <ellipse cx="67" cy="64" rx="62" ry="56" fill="url(#emblemGlow)"/>
      <g>
        {logo_emblem}
      </g>
      <text x="142" y="75" font-family="Geist, DejaVu Sans, sans-serif" font-size="60" font-weight="700" letter-spacing="-1.2" fill="#f3f4f8">Ringo</text>
      <text x="326" y="75" font-family="Geist, DejaVu Sans, sans-serif" font-size="60" font-weight="700" letter-spacing="-1.0" fill="url(#osGrad)">OS</text>
      <rect x="144" y="87" width="276" height="2.5" rx="1.25" fill="url(#accentRule)" fill-opacity="0.85"/>
      <text x="144" y="109" font-family="Geist, DejaVu Sans, sans-serif" font-size="15" font-weight="600" letter-spacing="3.6" fill="#9fb4d4">INTERACTIVE INSTALLER</text>
    </svg>
    """,
    )

    # 2. UEFI GRUB2 Background (1920x1080) — midnight slate canvas + subtle prism aura + Ringo watermark.
    wm_bg = emblem_rects(x0=1370, y0=460, cell=24.0, gap=2.4, rx=5.5, mono_fill="#74a8ff", opacity=0.045)
    wm_bg_left = emblem_rects(x0=-90, y0=640, cell=18.0, gap=1.8, rx=4.2, mono_fill="#29ffe3", opacity=0.028)
    write_svg(
        "background.svg",
        f"""<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="1920" height="1080" viewBox="0 0 1920 1080">
      <defs>
        <linearGradient id="bgGrad" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#07101c"/>
          <stop offset="52%" stop-color="#0d1a2a"/>
          <stop offset="100%" stop-color="#0a1426"/>
        </linearGradient>
        <radialGradient id="topGlow" cx="50%" cy="14%" r="48%">
          <stop offset="0%" stop-color="#0a84ff" stop-opacity="0.22"/>
          <stop offset="45%" stop-color="#19d1ff" stop-opacity="0.08"/>
          <stop offset="100%" stop-color="#0d1a2a" stop-opacity="0.0"/>
        </radialGradient>
        <radialGradient id="violetGlow" cx="82%" cy="76%" r="38%">
          <stop offset="0%" stop-color="#8966ff" stop-opacity="0.16"/>
          <stop offset="100%" stop-color="#0d1a2a" stop-opacity="0.0"/>
        </radialGradient>
        <radialGradient id="tealGlow" cx="18%" cy="84%" r="34%">
          <stop offset="0%" stop-color="#29ffe3" stop-opacity="0.10"/>
          <stop offset="100%" stop-color="#0d1a2a" stop-opacity="0.0"/>
        </radialGradient>
        <linearGradient id="prismBar" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="25%" stop-color="#19d1ff"/>
          <stop offset="50%" stop-color="#0a84ff"/>
          <stop offset="75%" stop-color="#5b76ff"/>
          <stop offset="100%" stop-color="#8966ff"/>
        </linearGradient>
      </defs>
      <rect width="1920" height="1080" fill="url(#bgGrad)"/>
      <rect width="1920" height="1080" fill="url(#topGlow)"/>
      <rect width="1920" height="1080" fill="url(#violetGlow)"/>
      <rect width="1920" height="1080" fill="url(#tealGlow)"/>
      <g>
        {wm_bg}
      </g>
      <g>
        {wm_bg_left}
      </g>
      <rect x="0" y="0" width="1920" height="4" fill="url(#prismBar)"/>
    </svg>
    """,
    )

    # 3. EFI Fallback Splash Image (1920x1080) — background + top centered Ringo emblem & title.
    efi_emblem = emblem_rects(x0=740, y0=56, cell=5.4, gap=0.5, rx=1.25)
    write_svg(
        "efi-splash.svg",
        f"""<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="1920" height="1080" viewBox="0 0 1920 1080">
      <defs>
        <linearGradient id="bgGrad" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#07101c"/>
          <stop offset="52%" stop-color="#0d1a2a"/>
          <stop offset="100%" stop-color="#0a1426"/>
        </linearGradient>
        <radialGradient id="topGlow" cx="50%" cy="14%" r="48%">
          <stop offset="0%" stop-color="#0a84ff" stop-opacity="0.24"/>
          <stop offset="48%" stop-color="#19d1ff" stop-opacity="0.08"/>
          <stop offset="100%" stop-color="#0d1a2a" stop-opacity="0.0"/>
        </radialGradient>
        <linearGradient id="osGrad" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="50%" stop-color="#19d1ff"/>
          <stop offset="100%" stop-color="#5b76ff"/>
        </linearGradient>
        <linearGradient id="prismBar" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="25%" stop-color="#19d1ff"/>
          <stop offset="50%" stop-color="#0a84ff"/>
          <stop offset="75%" stop-color="#5b76ff"/>
          <stop offset="100%" stop-color="#8966ff"/>
        </linearGradient>
      </defs>
      <rect width="1920" height="1080" fill="url(#bgGrad)"/>
      <rect width="1920" height="1080" fill="url(#topGlow)"/>
      <g>
        {wm_bg}
      </g>
      <rect x="0" y="0" width="1920" height="4" fill="url(#prismBar)"/>
      <g>
        {efi_emblem}
      </g>
      <text x="876" y="122" font-family="Geist, DejaVu Sans, sans-serif" font-size="64" font-weight="700" letter-spacing="-1.2" fill="#f3f4f8">Ringo</text>
      <text x="1072" y="122" font-family="Geist, DejaVu Sans, sans-serif" font-size="64" font-weight="700" letter-spacing="-1.0" fill="url(#osGrad)">OS</text>
      <rect x="878" y="134" width="286" height="2.5" rx="1.25" fill="url(#prismBar)" fill-opacity="0.85"/>
      <text x="878" y="158" font-family="Geist, DejaVu Sans, sans-serif" font-size="16" font-weight="600" letter-spacing="3.8" fill="#9fb4d4">INTERACTIVE INSTALLER</text>
    </svg>
    """,
    )

    # 4. Legacy BIOS ISOLINUX Splash Image (800x600) — centered top Ringo header + clean glass menu area below.
    bios_wm = emblem_rects(x0=560, y0=280, cell=12.0, gap=1.2, rx=2.8, mono_fill="#74a8ff", opacity=0.05)
    bios_emblem = emblem_rects(x0=238, y0=38, cell=3.7, gap=0.35, rx=0.85)
    write_svg(
        "bios-splash.svg",
        f"""<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="800" height="600" viewBox="0 0 800 600">
      <defs>
        <linearGradient id="bgGrad" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#07101c"/>
          <stop offset="50%" stop-color="#0d1a2a"/>
          <stop offset="100%" stop-color="#0a1426"/>
        </linearGradient>
        <radialGradient id="topGlow" cx="50%" cy="15%" r="55%">
          <stop offset="0%" stop-color="#0a84ff" stop-opacity="0.26"/>
          <stop offset="50%" stop-color="#29ffe3" stop-opacity="0.08"/>
          <stop offset="100%" stop-color="#0d1a2a" stop-opacity="0.0"/>
        </radialGradient>
        <radialGradient id="violetGlow" cx="85%" cy="80%" r="42%">
          <stop offset="0%" stop-color="#8966ff" stop-opacity="0.16"/>
          <stop offset="100%" stop-color="#0d1a2a" stop-opacity="0.0"/>
        </radialGradient>
        <linearGradient id="osGrad" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="50%" stop-color="#19d1ff"/>
          <stop offset="100%" stop-color="#5b76ff"/>
        </linearGradient>
        <linearGradient id="prismBar" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="25%" stop-color="#19d1ff"/>
          <stop offset="50%" stop-color="#0a84ff"/>
          <stop offset="75%" stop-color="#5b76ff"/>
          <stop offset="100%" stop-color="#8966ff"/>
        </linearGradient>
      </defs>
      <rect width="800" height="600" fill="url(#bgGrad)"/>
      <rect width="800" height="600" fill="url(#topGlow)"/>
      <rect width="800" height="600" fill="url(#violetGlow)"/>
      <g>
        {bios_wm}
      </g>
      <rect x="0" y="0" width="800" height="3" fill="url(#prismBar)"/>
      <g>
        {bios_emblem}
      </g>
      <text x="334" y="84" font-family="Geist, DejaVu Sans, sans-serif" font-size="46" font-weight="700" letter-spacing="-0.8" fill="#f3f4f8">Ringo</text>
      <text x="476" y="84" font-family="Geist, DejaVu Sans, sans-serif" font-size="46" font-weight="700" letter-spacing="-0.6" fill="url(#osGrad)">OS</text>
      <rect x="336" y="94" width="212" height="2" rx="1" fill="url(#prismBar)" fill-opacity="0.85"/>
      <text x="336" y="114" font-family="Geist, DejaVu Sans, sans-serif" font-size="12" font-weight="600" letter-spacing="2.8" fill="#9fb4d4">INTERACTIVE INSTALLER</text>
      <rect x="44" y="148" width="712" height="334" rx="16" fill="#101f34" fill-opacity="0.72" stroke="#365c8a" stroke-opacity="0.55" stroke-width="1.2"/>
      <line x1="60" y1="149" x2="740" y2="149" stroke="#63e0ff" stroke-opacity="0.28" stroke-width="1"/>
    </svg>
    """,
    )

    # 5. GRUB2 Installer Menu Icon (42x32) — sharp 5-color Ringo prism emblem.
    icon_emblem = emblem_rects(x0=7, y0=2, cell=1.4, gap=0.0, rx=0.18)
    write_svg(
        "icon-installer.svg",
        f"""<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="42" height="32" viewBox="0 0 42 32">
      <g>
        {icon_emblem}
      </g>
    </svg>
    """,
    )

    # 6. GRUB2 9-slice Boot Menu Panel (42x42 -> sliced into 14px corners + 14px edges/center).
    write_svg(
        "boot_menu_sheet.svg",
        """<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="42" height="42" viewBox="0 0 42 42">
      <rect x="0.75" y="0.75" width="40.5" height="40.5" rx="12" fill="#101f34" fill-opacity="0.88" stroke="#385f8f" stroke-opacity="0.72" stroke-width="1.5"/>
    </svg>
    """,
    )

    # 7. GRUB2 9-slice Selected Row Pill (42x36 -> sliced into 10px L/R, 4px T/B so GRUB doesn't overlap adjacent rows).
    write_svg(
        "select_sheet.svg",
        """<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="42" height="36" viewBox="0 0 42 36">
      <defs>
        <linearGradient id="selGrad" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0%" stop-color="#0a84ff" stop-opacity="0.46"/>
          <stop offset="100%" stop-color="#5b76ff" stop-opacity="0.32"/>
        </linearGradient>
      </defs>
      <rect x="0.75" y="0.75" width="40.5" height="34.5" rx="6" fill="url(#selGrad)" stroke="#58abff" stroke-opacity="0.75" stroke-width="1.2"/>
      <rect x="1.5" y="4" width="3" height="28" rx="1.5" fill="#29ffe3"/>
    </svg>
    """,
    )

    # 8. GRUB2 9-slice Terminal Box (42x42).
    write_svg(
        "terminal_sheet.svg",
        """<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="42" height="42" viewBox="0 0 42 42">
      <rect x="0.75" y="0.75" width="40.5" height="40.5" rx="10" fill="#08111e" fill-opacity="0.94" stroke="#2f527d" stroke-opacity="0.80" stroke-width="1.5"/>
    </svg>
    """,
    )

    # 9. Plymouth progress bar fill (320x12) with Ringo prism gradient.
    write_svg(
        "plymouth-progress-fill.svg",
        """<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="320" height="12" viewBox="0 0 320 12">
      <defs>
        <linearGradient id="barGrad" x1="0%" y1="0%" x2="100%" y2="0%">
          <stop offset="0%" stop-color="#29ffe3"/>
          <stop offset="50%" stop-color="#19d1ff"/>
          <stop offset="100%" stop-color="#0a84ff"/>
        </linearGradient>
      </defs>
      <rect width="320" height="12" rx="6" fill="url(#barGrad)"/>
    </svg>
    """,
    )
    write_svg(
        "plymouth-progress-track.svg",
        """<?xml version="1.0" encoding="UTF-8"?>
    <svg xmlns="http://www.w3.org/2000/svg" width="320" height="12" viewBox="0 0 320 12">
      <rect width="320" height="12" rx="6" fill="#ffffff" fill-opacity="0.16"/>
    </svg>
    """,
    )
  '';

  slicePngScript = pkgs.writeText "slice-9patch.py" ''
    import struct
    import sys
    import zlib
    import pathlib


    def read_png(path):
        data = pathlib.Path(path).read_bytes()
        assert data[:8] == b"\x89PNG\r\n\x1a\n"
        pos = 8
        width = height = bit_depth = color_type = 0
        idat = bytearray()
        while pos < len(data):
            length, ctype = struct.unpack(">I4s", data[pos : pos + 8])
            chunk = data[pos + 8 : pos + 8 + length]
            pos += 12 + length
            if ctype == b"IHDR":
                width, height, bit_depth, color_type, _, _, _ = struct.unpack(">IIBBBBB", chunk)
            elif ctype == b"IDAT":
                idat.extend(chunk)
            elif ctype == b"IEND":
                break
        assert bit_depth == 8 and color_type == 6, f"Expected 8-bit RGBA PNG, got {bit_depth}/{color_type}"
        raw = zlib.decompress(bytes(idat))
        bpp = 4
        stride = width * bpp
        out = [bytearray(stride) for _ in range(height)]

        def paeth(a, b, c):
            p = a + b - c
            pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
            if pa <= pb and pa <= pc:
                return a
            if pb <= pc:
                return b
            return c

        idx = 0
        for y in range(height):
            filt = raw[idx]
            idx += 1
            row = raw[idx : idx + stride]
            idx += stride
            dst = out[y]
            prev = out[y - 1] if y > 0 else None
            for i in range(stride):
                x = row[i]
                a = dst[i - bpp] if i >= bpp else 0
                b = prev[i] if prev is not None else 0
                c = prev[i - bpp] if (prev is not None and i >= bpp) else 0
                if filt == 0:
                    dst[i] = x
                elif filt == 1:
                    dst[i] = (x + a) & 0xFF
                elif filt == 2:
                    dst[i] = (x + b) & 0xFF
                elif filt == 3:
                    dst[i] = (x + ((a + b) >> 1)) & 0xFF
                elif filt == 4:
                    dst[i] = (x + paeth(a, b, c)) & 0xFF
                else:
                    raise ValueError(f"Unsupported filter {filt}")
        return width, height, out


    def write_png(path, width, height, rows):
        def chunk(ctype, payload):
            return (
                struct.pack(">I", len(payload))
                + ctype
                + payload
                + struct.pack(">I", zlib.crc32(ctype + payload) & 0xFFFFFFFF)
            )

        raw = bytearray()
        for r in rows:
            raw.append(0)
            raw.extend(r)
        ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
        png = (
            b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
            + chunk(b"IEND", b"")
        )
        pathlib.Path(path).write_bytes(png)


    def crop(rows, x0, y0, x1, y1):
        return [rows[y][x0 * 4 : x1 * 4] for y in range(y0, y1)]


    src, out_dir, prefix, edge_x, edge_y = sys.argv[1], pathlib.Path(sys.argv[2]), sys.argv[3], int(sys.argv[4]), int(sys.argv[5])
    w, h, rows = read_png(src)
    xs = [("w", 0, edge_x), ("", edge_x, w - edge_x), ("e", w - edge_x, w)]
    ys = [("n", 0, edge_y), ("", edge_y, h - edge_y), ("s", h - edge_y, h)]
    for yn, y0, y1 in ys:
        for xn, x0, x1 in xs:
            suffix = (yn + xn) or "c"
            write_png(out_dir / f"{prefix}_{suffix}.png", x1 - x0, y1 - y0, crop(rows, x0, y0, x1, y1))
  '';

  # Base generated PNG bundle (reused by grubTheme, efiSplashImage, biosSplashImage).
  generatedAssets = pkgs.runCommand "ringo-installer-boot-assets" {
    nativeBuildInputs = [
      pkgs.python3
      pkgs.librsvg
    ];
    FONTCONFIG_FILE = fontsConf;
  } ''
    mkdir -p "$TMPDIR/svgs" "$out"
    python3 ${genSvgScript} ${emblemGrid} "$TMPDIR/svgs"

    rsvg-convert --width 460  --height 128  "$TMPDIR/svgs/logo.svg"                   > "$out/logo.png"
    rsvg-convert --width 1920 --height 1080 "$TMPDIR/svgs/background.svg"             > "$out/background.png"
    rsvg-convert --width 1920 --height 1080 "$TMPDIR/svgs/efi-splash.svg"             > "$out/efi-splash.png"
    rsvg-convert --width 800  --height 600  "$TMPDIR/svgs/bios-splash.svg"            > "$out/bios-splash.png"
    rsvg-convert --width 42   --height 32   "$TMPDIR/svgs/icon-installer.svg"         > "$out/icon-installer.png"
    rsvg-convert --width 42   --height 42   "$TMPDIR/svgs/boot_menu_sheet.svg"        > "$TMPDIR/boot_menu_sheet.png"
    rsvg-convert --width 42   --height 36   "$TMPDIR/svgs/select_sheet.svg"           > "$TMPDIR/select_sheet.png"
    rsvg-convert --width 42   --height 42   "$TMPDIR/svgs/terminal_sheet.svg"         > "$TMPDIR/terminal_sheet.png"
    rsvg-convert --width 320  --height 12   "$TMPDIR/svgs/plymouth-progress-fill.svg"  > "$out/plymouth-progress-fill.png"
    rsvg-convert --width 320  --height 12   "$TMPDIR/svgs/plymouth-progress-track.svg" > "$out/plymouth-progress-track.png"

    mkdir -p "$out/slices"
    python3 ${slicePngScript} "$TMPDIR/boot_menu_sheet.png" "$out/slices" "boot_menu" 14 14
    python3 ${slicePngScript} "$TMPDIR/select_sheet.png"    "$out/slices" "select"    10 4
    python3 ${slicePngScript} "$TMPDIR/terminal_sheet.png"  "$out/slices" "terminal"  12 12
  '';

  grubTheme = pkgs.runCommand "ringo-installer-grub2-theme" {
    nativeBuildInputs = [
      pkgs.buildPackages.grub2_efi
      pkgs.librsvg
    ];
  } ''
    mkdir -p "$out/icons"

    cp ${generatedAssets}/background.png "$out/background.png"
    cp ${generatedAssets}/logo.png       "$out/logo.png"
    cp ${generatedAssets}/slices/*.png   "$out/"

    # Main installer entry icon = 5-color Ringo prism emblem.
    cp ${generatedAssets}/icon-installer.png "$out/icons/installer.png"

    # Re-color auxiliary Breeze boot-menu SVG icons from nixos-grub2-theme for dark Ringo glass.
    for svg in ${pkgs.nixos-grub2-theme}/icons/*.svg; do
      name="$(basename "$svg" .svg)"
      if [ "$name" = "installer" ]; then
        continue
      fi
      sed -e 's/#4d4d4d/#d4e2f4/gI' -e 's/#232627/#d4e2f4/gI' "$svg" > "$TMPDIR/$name.svg"
      rsvg-convert --width 42 --height 32 "$TMPDIR/$name.svg" > "$out/icons/$name.png"
    done

    grub-mkfont -s 18 -n "Ringo Sans" "${pkgs.dejavu_fonts}/share/fonts/truetype/DejaVuSans.ttf"      -o "$out/ringo-regular-18.pf2"
    grub-mkfont -s 18 -n "Ringo Sans" "${pkgs.dejavu_fonts}/share/fonts/truetype/DejaVuSans-Bold.ttf" -o "$out/ringo-bold-18.pf2"
    grub-mkfont -s 14 -n "Ringo Sans" "${pkgs.dejavu_fonts}/share/fonts/truetype/DejaVuSans.ttf"      -o "$out/ringo-small-14.pf2"

    cat > "$out/theme.txt" <<'EOF'
# Ringo OS Installer — GRUB2 UEFI Dark Prism Theme
title-text: ""
title-font: "Ringo Sans Bold 18"
title-color: "#f3f4f8"

desktop-image: "background.png"
desktop-image-scale-method: "stretch"
desktop-color: "#0d1a2a"

message-font: "Ringo Sans Regular 14"
message-color: "#9fb4d4"

terminal-font: "Unifont Regular"
terminal-box: "terminal_*.png"
terminal-border: "12"

+ image {
  top = 5%
  left = 50%-230
  width = 460
  height = 128
  file = "logo.png"
}

+ boot_menu {
  left = 50%-410
  width = 820
  top = 5%+152
  height = 100%-5%-152-13%

  item_font = "Ringo Sans Regular 18"
  item_color = "#d4e2f4"
  item_height = 42
  item_icon_space = 14
  item_spacing = 12
  item_padding = 12

  selected_item_font = "Ringo Sans Bold 18"
  selected_item_color = "#ffffff"
  selected_item_pixmap_style = "select_*.png"

  icon_height = 32
  icon_width = 42

  scrollbar = false
  menu_pixmap_style = "boot_menu_*.png"
}

+ progress_bar {
  id = "__timeout__"
  top = 92%-18
  left = 50%-26%
  width = 52%
  height = 30
  show_text = true
  font = "Ringo Sans Regular 14"
  text_color = "#f3f4f8"
  text = "@TIMEOUT_NOTIFICATION_MIDDLE@"

  border_color = "#2f527d"
  bg_color = "#101f34"
  fg_color = "#0a84ff"
}

+ label {
  top = 96%
  left = 0
  width = 100%
  align = "center"
  font = "Ringo Sans Regular 14"
  color = "#8fa4c8"
  text = "Up/Down Select   •   Enter Boot   •   E Edit   •   T Text Mode"
}
EOF
  '';

  plymouthTheme = pkgs.stdenvNoCC.mkDerivation {
    pname = "ringo-installer-plymouth-theme";
    version = "1.0";
    src = plymouthSrc;

    installPhase = ''
      runHook preInstall

      themeDir="$out/share/plymouth/themes/ringo-installer"
      mkdir -p "$themeDir"

      # Match Ringo's signature #0d1a2a dark slate backdrop for a seamless transition
      # from GRUB / ISOLINUX -> Plymouth -> Ringo Interactive Installer.
      sed \
        -e 's/Window.SetBackgroundTopColor(0.0, 0.0, 0.0);/Window.SetBackgroundTopColor(0.051, 0.102, 0.165);/' \
        -e 's/Window.SetBackgroundBottomColor(0.0, 0.0, 0.0);/Window.SetBackgroundBottomColor(0.051, 0.102, 0.165);/' \
        ringo.script > "$themeDir/ringo.script"

      ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-tuigreet-theme-sync \
        --render-default-plymouth-logo "$themeDir/ringo-logo.png"
      cp ${generatedAssets}/plymouth-progress-track.png "$themeDir/progress-track.png"
      cp ${generatedAssets}/plymouth-progress-fill.png  "$themeDir/progress-fill.png"

      cat > "$themeDir/ringo-installer.plymouth" <<EOF
[Plymouth Theme]
Name=Ringo Installer
Description=Ringo OS Installer dark prism boot splash
ModuleName=script

[script]
ImageDir=$themeDir
ScriptFile=$themeDir/ringo.script
ConsoleLogBackgroundColor=0x0d1a2a
EOF

      runHook postInstall
    '';
  };
in
{
  inherit generatedAssets grubTheme plymouthTheme;
  efiSplashImage = "${generatedAssets}/efi-splash.png";
  biosSplashImage = "${generatedAssets}/bios-splash.png";
  plymouthLogo = "${plymouthTheme}/share/plymouth/themes/ringo-installer/ringo-logo.png";

  syslinuxTheme = ''
    MENU TITLE Ringo OS Installer
    MENU RESOLUTION 800 600
    MENU CLEAR
    MENU VSHIFT 9
    MENU ROWS 7
    MENU WIDTH 78
    MENU MARGIN 7
    MENU CMDLINEROW -4
    MENU TIMEOUTROW -3
    MENU TABMSGROW  -2
    MENU HELPMSGROW -1
    MENU HELPMSGENDROW -1

    #                                FG:AARRGGBB  BG:AARRGGBB   shadow
    MENU COLOR BORDER       30;44      #00000000    #00000000   none
    MENU COLOR SCREEN       37;40      #FFF3F4F8    #000D1A2A   none
    MENU COLOR TABMSG       36;40      #FF8FA4C8    #00000000   none
    MENU COLOR TIMEOUT      1;36;40    #FF29FFE3    #00000000   none
    MENU COLOR TIMEOUT_MSG  37;40      #FFD4E2F4    #00000000   none
    MENU COLOR CMDMARK      1;36;40    #FF29FFE3    #00000000   none
    MENU COLOR CMDLINE      37;40      #FFF3F4F8    #00000000   none
    MENU COLOR TITLE        1;36;44    #00000000    #00000000   none
    MENU COLOR UNSEL        37;44      #FFD4E2F4    #00000000   none
    MENU COLOR SEL          7;37;40    #FFFFFFFF    #FF0A84FF   std
    MENU COLOR HOTKEY       1;36;44    #FF29FFE3    #00000000   none
    MENU COLOR HOTSEL       1;37;44    #FFFFFFFF    #FF0A84FF   std
  '';
}
