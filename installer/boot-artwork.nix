# installer/boot-artwork.nix — Ringo OS インストールメディア専用の起動画面・ブートローダー資産。
#
# - UEFI GRUB2 テーマ (`grubTheme`)・EFI スプラッシュ (`efiSplashImage`)
# - Legacy BIOS ISOLINUX スプラッシュ (`biosSplashImage`)・ダーク配色 (`syslinuxTheme`)
# - インストーラー専用 Plymouth テーマ (`plymouthTheme`)
#
# 公式 SSOT (`desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt`) と
# Ringo ダークプリズム配色 (#0d1a2a + #29ffe3 / #19d1ff / #0a84ff / #5b76ff / #8966ff) から
# 16bit ピクセルアート調のタイトル・Bayer ディザ背景・ピクセル枠・セグメント進捗バーを
# ビルド時に決定論的に PNG / PF2 として直接生成する。

{ pkgs }:

let
  emblemGrid = ../desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt;
  plymouthSrc = ../desktop/ringo/themes/plymouth-ringo;
  departureMonoOtf = "${pkgs.departure-mono}/share/fonts/otf/DepartureMono-Regular.otf";

  genAssetsScript = pkgs.writeText "gen-ringo-pixel-boot-assets.py" ''
    import math
    import pathlib
    import struct
    import sys
    import zlib

    grid_path = pathlib.Path(sys.argv[1])
    out_dir = pathlib.Path(sys.argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)
    slices_dir = out_dir / "slices"
    slices_dir.mkdir(parents=True, exist_ok=True)

    EMBLEM_GRID = [line.rstrip("\n") for line in grid_path.read_text().splitlines() if line.strip()]

    # Ringo 5-color prism palette + specular highlights
    PALETTE = {
        "0": (0x29, 0xFF, 0xE3),  # Aqua Teal
        "1": (0x19, 0xD1, 0xFF),  # Sky Cyan
        "2": (0x0A, 0x84, 0xFF),  # Ringo Electric Blue
        "3": (0x5B, 0x76, 0xFF),  # Indigo
        "4": (0x89, 0x66, 0xFF),  # Violet
        "A": (0x6D, 0xFF, 0xEC),  # Specular Aqua
        "B": (0x63, 0xE0, 0xFF),  # Specular Cyan
        "C": (0x58, 0xAB, 0xFF),  # Specular Blue
        "D": (0x8F, 0xA2, 0xFF),  # Specular Indigo
        "E": (0xAF, 0x97, 0xFF),  # Specular Violet
    }
    PRISM_BANDS = [
        (0x29, 0xFF, 0xE3),
        (0x19, 0xD1, 0xFF),
        (0x0A, 0x84, 0xFF),
        (0x5B, 0x76, 0xFF),
        (0x89, 0x66, 0xFF),
    ]
    PRISM_SPEC = [
        (0x6D, 0xFF, 0xEC),
        (0x63, 0xE0, 0xFF),
        (0x58, 0xAB, 0xFF),
        (0x8F, 0xA2, 0xFF),
        (0xAF, 0x97, 0xFF),
    ]

    # 4x4 Bayer ordered dithering matrix (values 0..15)
    BAYER4 = (
        (0, 8, 2, 10),
        (12, 4, 14, 6),
        (3, 11, 1, 9),
        (15, 7, 13, 5),
    )

    # Custom chunky 10-row (13-row with descender) pixel display font for "Ringo OS"
    BIG_GLYPHS = {
        "R": [
            "######.",
            "#######",
            "##...##",
            "##...##",
            "######.",
            "#####..",
            "##..##.",
            "##...##",
            "##...##",
            "##...##",
        ],
        "i": [
            "##",
            "##",
            "..",
            "##",
            "##",
            "##",
            "##",
            "##",
            "##",
            "##",
        ],
        "n": [
            ".......",
            ".......",
            ".......",
            "######.",
            "#######",
            "##...##",
            "##...##",
            "##...##",
            "##...##",
            "##...##",
        ],
        "g": [
            ".......",
            ".......",
            ".......",
            ".######",
            "#######",
            "##...##",
            "##...##",
            "##...##",
            "#######",
            ".######",
            ".....##",
            "######.",
            ".####..",
        ],
        "o": [
            ".......",
            ".......",
            ".......",
            ".#####.",
            "#######",
            "##...##",
            "##...##",
            "##...##",
            "#######",
            ".#####.",
        ],
        "O": [
            ".#####.",
            "#######",
            "##...##",
            "##...##",
            "##...##",
            "##...##",
            "##...##",
            "##...##",
            "#######",
            ".#####.",
        ],
        "S": [
            ".#####.",
            "#######",
            "##...##",
            "##.....",
            ".#####.",
            "..#####",
            ".....##",
            "##...##",
            "#######",
            ".#####.",
        ],
        " ": [
            "...",
        ] * 10,
    }

    # Crisp 5x7 pixel font for "INTERACTIVE INSTALLER"
    SMALL_GLYPHS = {
        "A": ["..#..", ".#.#.", "#...#", "#####", "#...#", "#...#", "#...#"],
        "C": [".####", "#....", "#....", "#....", "#....", "#....", ".####"],
        "E": ["#####", "#....", "#....", "####.", "#....", "#....", "#####"],
        "I": [".###.", "..#..", "..#..", "..#..", "..#..", "..#..", ".###."],
        "L": ["#....", "#....", "#....", "#....", "#....", "#....", "#####"],
        "N": ["#...#", "##..#", "#.#.#", "#..##", "#...#", "#...#", "#...#"],
        "R": ["####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#"],
        "S": [".####", "#....", "#....", ".###.", "....#", "....#", "####."],
        "T": ["#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."],
        "V": ["#...#", "#...#", "#...#", "#...#", "#...#", ".#.#.", "..#.."],
        " ": [".....", ".....", ".....", ".....", ".....", ".....", "....."],
    }


    class Canvas:
        """Fast pure-Python RGBA8 pixel buffer with crisp integer drawing primitives."""

        __slots__ = ("w", "h", "rows")

        def __init__(self, w, h, fill=(0, 0, 0, 0)):
            self.w = w
            self.h = h
            row_proto = bytes(fill) * w
            self.rows = [bytearray(row_proto) for _ in range(h)]

        def blend_px(self, x, y, r, g, b, a):
            if x < 0 or y < 0 or x >= self.w or y >= self.h or a <= 0:
                return
            row = self.rows[y]
            i = x * 4
            if a >= 255:
                row[i] = r
                row[i + 1] = g
                row[i + 2] = b
                row[i + 3] = 255
                return
            da = row[i + 3]
            if da == 0:
                row[i] = r
                row[i + 1] = g
                row[i + 2] = b
                row[i + 3] = a
                return
            inv = 255 - a
            out_a = a + (da * inv + 127) // 255
            if out_a == 0:
                return
            row[i] = min(255, (r * a + (row[i] * da * inv + 127) // 255 + out_a // 2) // out_a)
            row[i + 1] = min(255, (g * a + (row[i + 1] * da * inv + 127) // 255 + out_a // 2) // out_a)
            row[i + 2] = min(255, (b * a + (row[i + 2] * da * inv + 127) // 255 + out_a // 2) // out_a)
            row[i + 3] = min(255, out_a)

        def fill_rect(self, x0, y0, w, h, color):
            r, g, b, a = color
            if a <= 0 or w <= 0 or h <= 0:
                return
            x1 = min(self.w, x0 + w)
            y1 = min(self.h, y0 + h)
            x0 = max(0, x0)
            y0 = max(0, y0)
            if x0 >= x1 or y0 >= y1:
                return
            span_w = x1 - x0
            if a >= 255:
                chunk = bytes((r, g, b, 255)) * span_w
                i0 = x0 * 4
                i1 = x1 * 4
                for y in range(y0, y1):
                    self.rows[y][i0:i1] = chunk
            else:
                for y in range(y0, y1):
                    for x in range(x0, x1):
                        self.blend_px(x, y, r, g, b, a)

        def blit(self, src, dx, dy):
            for sy in range(src.h):
                ty = dy + sy
                if ty < 0 or ty >= self.h:
                    continue
                srow = src.rows[sy]
                for sx in range(src.w):
                    tx = dx + sx
                    if tx < 0 or tx >= self.w:
                        continue
                    si = sx * 4
                    a = srow[si + 3]
                    if a:
                        self.blend_px(tx, ty, srow[si], srow[si + 1], srow[si + 2], a)

        def save_png(self, path, level=6):
            def chunk(ctype, payload):
                return (
                    struct.pack(">I", len(payload))
                    + ctype
                    + payload
                    + struct.pack(">I", zlib.crc32(ctype + payload) & 0xFFFFFFFF)
                )

            raw = bytearray()
            for r in self.rows:
                raw.append(0)
                raw.extend(r)
            ihdr = struct.pack(">IIBBBBB", self.w, self.h, 8, 6, 0, 0, 0)
            png = (
                b"\x89PNG\r\n\x1a\n"
                + chunk(b"IHDR", ihdr)
                + chunk(b"IDAT", zlib.compress(bytes(raw), level))
                + chunk(b"IEND", b"")
            )
            pathlib.Path(path).write_bytes(png)

        def slice_9patch(self, out_dir, prefix, edge_x, edge_y):
            xs = [("w", 0, edge_x), ("", edge_x, self.w - edge_x), ("e", self.w - edge_x, self.w)]
            ys = [("n", 0, edge_y), ("", edge_y, self.h - edge_y), ("s", self.h - edge_y, self.h)]
            for yn, y0, y1 in ys:
                for xn, x0, x1 in xs:
                    suffix = (yn + xn) or "c"
                    sub = Canvas(x1 - x0, y1 - y0)
                    for sy, y in enumerate(range(y0, y1)):
                        sub.rows[sy][:] = self.rows[y][x0 * 4 : x1 * 4]
                    sub.save_png(out_dir / f"{prefix}_{suffix}.png", level=9)


    def lerp_rgb(c1, c2, t):
        t = max(0.0, min(1.0, t))
        return (
            int(c1[0] + (c2[0] - c1[0]) * t + 0.5),
            int(c1[1] + (c2[1] - c1[1]) * t + 0.5),
            int(c1[2] + (c2[2] - c1[2]) * t + 0.5),
        )


    def quantize_bayer(val, ramp, gx, gy):
        """Ordered 4x4 Bayer dither quantization across a discrete color ramp."""
        val = max(0.0, min(0.9999, val))
        scaled = val * (len(ramp) - 1)
        idx = int(scaled)
        frac = scaled - idx
        threshold = (BAYER4[gy & 3][gx & 3] + 0.5) / 16.0
        if frac > threshold and idx + 1 < len(ramp):
            idx += 1
        return ramp[idx]


    def draw_emblem(cv, x0, y0, cell, gap=1, mono_color=None, alpha=255, shadow=False):
        tile = max(1, cell - gap)
        if shadow:
            sh = max(1, cell // 2)
            for r, line in enumerate(EMBLEM_GRID):
                for c, ch in enumerate(line):
                    if ch in PALETTE:
                        cv.fill_rect(x0 + c * cell + sh, y0 + r * cell + sh, tile, tile, (4, 10, 20, 170))
        for r, line in enumerate(EMBLEM_GRID):
            for c, ch in enumerate(line):
                if ch not in PALETTE:
                    continue
                rgb = mono_color if mono_color else PALETTE[ch]
                cv.fill_rect(x0 + c * cell, y0 + r * cell, tile, tile, (rgb[0], rgb[1], rgb[2], alpha))


    def draw_pixel_sparkle(cv, cx, cy, size, rgb, alpha):
        """Draws a crisp 16-bit pixel plus/diamond sparkle."""
        r, g, b = rgb
        cv.fill_rect(cx, cy, size, size, (r, g, b, alpha))
        mid_a = int(alpha * 0.65)
        tip_a = int(alpha * 0.30)
        for dx, dy in ((-1, 0), (1, 0), (0, -1), (0, 1)):
            cv.fill_rect(cx + dx * size, cy + dy * size, size, size, (r, g, b, mid_a))
        for dx, dy in ((-2, 0), (2, 0), (0, -2), (0, 2)):
            cv.fill_rect(cx + dx * size, cy + dy * size, size, size, (r, g, b, tip_a))


    def draw_pixel_bevel_panel(cv, x0, y0, w, h, step, fill, border, inner_hi, corner_accent):
        """Draws a crisp pixel-stepped chamfered panel with 16-bit corner brackets."""
        # Stepped fill (2-tier pixel chamfer at each corner)
        cv.fill_rect(x0 + step * 2, y0, w - step * 4, h, fill)
        cv.fill_rect(x0 + step, y0 + step, w - step * 2, h - step * 2, fill)
        cv.fill_rect(x0, y0 + step * 2, w, h - step * 4, fill)

        # Outer pixel border
        cv.fill_rect(x0 + step * 2, y0, w - step * 4, step, border)
        cv.fill_rect(x0 + step * 2, y0 + h - step, w - step * 4, step, border)
        cv.fill_rect(x0, y0 + step * 2, step, h - step * 4, border)
        cv.fill_rect(x0 + w - step, y0 + step * 2, step, h - step * 4, border)

        # Chamfered diagonal corner pixels
        for cx, cy in (
            (x0 + step, y0 + step),
            (x0 + w - step * 2, y0 + step),
            (x0 + step, y0 + h - step * 2),
            (x0 + w - step * 2, y0 + h - step * 2),
        ):
            cv.fill_rect(cx, cy, step, step, border)

        # Top inner highlight pixel line
        if inner_hi[3] > 0:
            cv.fill_rect(x0 + step * 3, y0 + step, w - step * 6, step, inner_hi)

        # Subtle Ringo cyan corner pixel accents
        if corner_accent[3] > 0:
            cv.fill_rect(x0 + step * 2, y0, step * 3, step, corner_accent)
            cv.fill_rect(x0 + w - step * 5, y0, step * 3, step, corner_accent)
            cv.fill_rect(x0 + step * 2, y0 + h - step, step * 3, step, corner_accent)
            cv.fill_rect(x0 + w - step * 5, y0 + h - step, step * 3, step, corner_accent)


    def build_pixel_background(w, h, macro, is_bios=False):
        """Builds a crisp Bayer-dithered pixel-art Ringo midnight prism background."""
        cv = Canvas(w, h, (0x08, 0x11, 0x1E, 255))

        # Discrete midnight navy ramp (for crisp ordered Bayer dithering)
        sky_ramp = [
            (0x06, 0x0E, 0x1A),
            (0x09, 0x14, 0x24),
            (0x0C, 0x19, 0x2C),
            (0x10, 0x20, 0x36),
            (0x14, 0x28, 0x42),
            (0x19, 0x33, 0x54),
        ]
        teal_ramp = [
            (0x0B, 0x1E, 0x2E),
            (0x0E, 0x2A, 0x3D),
            (0x12, 0x39, 0x4D),
            (0x19, 0x4E, 0x62),
        ]
        violet_ramp = [
            (0x11, 0x18, 0x32),
            (0x18, 0x1E, 0x42),
            (0x22, 0x24, 0x56),
            (0x2E, 0x2B, 0x6C),
        ]

        cols = (w + macro - 1) // macro
        rows = (h + macro - 1) // macro

        for gy in range(rows):
            ny = gy / max(1, rows - 1)
            for gx in range(cols):
                nx = gx / max(1, cols - 1)

                # Top-center radial glow behind the Ringo header + subtle vertical midnight depth
                dx_top = (nx - 0.50) * 1.45
                dy_top = (ny - 0.13) * 1.85
                d_top = math.hypot(dx_top, dy_top)
                top_glow = max(0.0, 1.0 - d_top * 1.35) ** 1.6

                # Base vertical band: slightly brighter in upper-middle, deeper at outer edges
                edge_vig = 1.0 - 0.55 * ((nx - 0.5) * 2.0) ** 2
                base_val = 0.20 + 0.24 * edge_vig * (1.0 - abs(ny - 0.36)) + 0.56 * top_glow
                rgb = quantize_bayer(base_val, sky_ramp, gx, gy)

                # Bottom-left aqua-teal pixel-dithered aura
                d_teal = math.hypot((nx - 0.11) * 1.65, (ny - 0.86) * 1.35)
                teal_strength = max(0.0, 1.0 - d_teal * 1.85) ** 1.4
                if teal_strength > 0.04:
                    bayer_t = (BAYER4[gy & 3][gx & 3] + 0.5) / 16.0
                    if teal_strength * 1.15 > bayer_t:
                        rgb = quantize_bayer(teal_strength, teal_ramp, gx, gy)

                # Bottom-right indigo-violet pixel-dithered aura
                d_vio = math.hypot((nx - 0.89) * 1.55, (ny - 0.79) * 1.25)
                vio_strength = max(0.0, 1.0 - d_vio * 1.75) ** 1.35
                if vio_strength > 0.04:
                    bayer_v = (BAYER4[gy & 3][gx & 3] + 0.5) / 16.0
                    if vio_strength * 1.15 > bayer_v:
                        rgb = quantize_bayer(vio_strength, violet_ramp, gx, gy)

                # Subtle pixel mosaic checkerboard variation (every 2 macro cells)
                if ((gx + gy) & 1) == 0:
                    rgb = (min(255, rgb[0] + 2), min(255, rgb[1] + 3), min(255, rgb[2] + 4))

                cv.fill_rect(gx * macro, gy * macro, macro, macro, (rgb[0], rgb[1], rgb[2], 255))

        # Crisp subtle pixel tile gridlines (every 2 macro cells -> 16px on 1080p, 10px on BIOS)
        grid_step = macro * 2
        grid_col = (0x04, 0x09, 0x13, 62)
        for x in range(0, w, grid_step):
            cv.fill_rect(x, 0, 1, h, grid_col)
        for y in range(0, h, grid_step):
            cv.fill_rect(0, y, w, 1, grid_col)

        # Pixel-mosaic Ringo emblem watermarks in outer margins (zero overlap with center menu)
        if not is_bios:
            draw_emblem(cv, x0=1376, y0=456, cell=24, gap=3, mono_color=(0x6C, 0x9F, 0xFF), alpha=18)
            draw_emblem(cv, x0=-96, y0=608, cell=20, gap=3, mono_color=(0x29, 0xFF, 0xE3), alpha=14)
        else:
            draw_emblem(cv, x0=560, y0=280, cell=12, gap=2, mono_color=(0x6C, 0x9F, 0xFF), alpha=20)
            draw_emblem(cv, x0=-30, y0=365, cell=10, gap=2, mono_color=(0x29, 0xFF, 0xE3), alpha=14)

        # Tasteful 16-bit pixel prism sparkles & pixel dust in outer margins only
        if not is_bios:
            sparkles = [
                (112, 136, 4, (0x29, 0xFF, 0xE3), 130),
                (272, 232, 3, (0x63, 0xE0, 0xFF), 95),
                (160, 416, 4, (0x58, 0xAB, 0xFF), 80),
                (336, 624, 3, (0x29, 0xFF, 0xE3), 90),
                (192, 864, 4, (0x29, 0xFF, 0xE3), 120),
                (416, 920, 3, (0x19, 0xD1, 0xFF), 80),
                (1776, 128, 4, (0xAF, 0x97, 0xFF), 130),
                (1616, 240, 3, (0x63, 0xE0, 0xFF), 95),
                (1808, 368, 3, (0x5B, 0x76, 0xFF), 85),
                (1520, 176, 3, (0x29, 0xFF, 0xE3), 85),
                (1760, 888, 4, (0x89, 0x66, 0xFF), 125),
                (1472, 936, 3, (0x58, 0xAB, 0xFF), 85),
            ]
            # Pixel-stepped decorative corner L-brackets in the outer frame
            corner_col = (0x29, 0xFF, 0xE3, 72)
            cv.fill_rect(28, 32, 40, 4, corner_col)
            cv.fill_rect(28, 32, 4, 40, corner_col)
            cv.fill_rect(w - 68, 32, 40, 4, (0x89, 0x66, 0xFF, 82))
            cv.fill_rect(w - 32, 32, 4, 40, (0x89, 0x66, 0xFF, 82))
            cv.fill_rect(28, h - 36, 40, 4, corner_col)
            cv.fill_rect(28, h - 72, 4, 40, corner_col)
            cv.fill_rect(w - 68, h - 36, 40, 4, (0x89, 0x66, 0xFF, 82))
            cv.fill_rect(w - 32, h - 72, 4, 40, (0x89, 0x66, 0xFF, 82))
        else:
            sparkles = [
                (45, 55, 3, (0x29, 0xFF, 0xE3), 130),
                (125, 95, 2, (0x63, 0xE0, 0xFF), 95),
                (735, 55, 3, (0xAF, 0x97, 0xFF), 130),
                (675, 105, 2, (0x58, 0xAB, 0xFF), 95),
                (30, 535, 3, (0x29, 0xFF, 0xE3), 115),
                (760, 535, 3, (0x89, 0x66, 0xFF), 115),
            ]
        for sx, sy, ssz, srgb, sa in sparkles:
            draw_pixel_sparkle(cv, sx, sy, ssz, srgb, sa)

        # Top edge segmented pixel prism strip (chunky pixel blocks cycling the 5 Ringo prism hues)
        bar_h = 8 if not is_bios else 5
        seg_w = 32 if not is_bios else 20
        seg_gap = 2
        num_segs = (w + seg_w - 1) // seg_w
        for idx in range(num_segs):
            t = idx / max(1, num_segs - 1) * (len(PRISM_BANDS) - 1)
            b_idx = min(len(PRISM_BANDS) - 2, int(t))
            rgb = lerp_rgb(PRISM_BANDS[b_idx], PRISM_BANDS[b_idx + 1], t - b_idx)
            spec = lerp_rgb(PRISM_SPEC[b_idx], PRISM_SPEC[b_idx + 1], t - b_idx)
            bx = idx * seg_w
            bw = min(seg_w - seg_gap, w - bx)
            cv.fill_rect(bx, 0, bw, bar_h, (rgb[0], rgb[1], rgb[2], 255))
            cv.fill_rect(bx, 0, bw, 2, (spec[0], spec[1], spec[2], 255))

        # Subtle bottom edge pixel accent strip
        bot_h = 4 if not is_bios else 3
        for idx in range(num_segs):
            t = idx / max(1, num_segs - 1) * (len(PRISM_BANDS) - 1)
            b_idx = min(len(PRISM_BANDS) - 2, int(t))
            rgb = lerp_rgb(PRISM_BANDS[b_idx], PRISM_BANDS[b_idx + 1], t - b_idx)
            bx = idx * seg_w
            bw = min(seg_w - seg_gap, w - bx)
            cv.fill_rect(bx, h - bot_h, bw, bot_h, (rgb[0], rgb[1], rgb[2], 140))

        return cv


    def draw_big_pixel_wordmark(cv, x0, y0, cell, gap=1):
        """Draws chunky pixel-tile 'Ringo OS' with crisp tile seams, specular top & clean pixel drop-shadow."""
        tile = max(1, cell - gap)
        sh = max(2, cell // 3)
        cx = x0
        text = "Ringo OS"
        os_start = 6  # index of 'O' in "Ringo OS"

        # Pass 1: crisp silhouette drop-shadow behind each glyph (drawn solid so tile seams stay clean)
        sx_cur = x0
        for ch in text:
            glyph = BIG_GLYPHS[ch]
            gw = len(glyph[0])
            for r, line in enumerate(glyph):
                for c, bit in enumerate(line):
                    if bit == "#":
                        cv.fill_rect(sx_cur + c * cell + sh, y0 + r * cell + sh, cell, cell, (4, 9, 18, 220))
            if ch == " ":
                sx_cur += gw * cell
            else:
                sx_cur += (gw + 2) * cell

        # Pass 2: main lit pixel tiles
        for idx, ch in enumerate(text):
            glyph = BIG_GLYPHS[ch]
            gw = len(glyph[0])
            is_os = idx >= os_start

            for r, line in enumerate(glyph):
                for c, bit in enumerate(line):
                    if bit != "#":
                        continue
                    px = cx + c * cell
                    py = y0 + r * cell
                    if is_os:
                        band = min(4, r // 2)
                        rgb = PRISM_BANDS[band]
                        spec = PRISM_SPEC[band]
                        cv.fill_rect(px, py, tile, tile, (rgb[0], rgb[1], rgb[2], 255))
                        if r % 2 == 0 and tile >= 3:
                            cv.fill_rect(px, py, tile, 1, (spec[0], spec[1], spec[2], 255))
                    else:
                        if r <= 1 or (ch in ("n", "g", "o") and r == 3):
                            rgb = (0xFF, 0xFF, 0xFF)
                        elif r >= 8:
                            rgb = (0xCE, 0xE0, 0xF6)
                        else:
                            rgb = (0xF2, 0xF6, 0xFC)
                        cv.fill_rect(px, py, tile, tile, (rgb[0], rgb[1], rgb[2], 255))
                        if tile >= 4:
                            cv.fill_rect(px, py, tile, 1, (0xFF, 0xFF, 0xFF, 115))
            if ch == " ":
                cx += gw * cell
            else:
                cx += (gw + 2) * cell
        return cx - x0 - 2 * cell


    def draw_small_pixel_text(cv, text, x0, y0, px_size, rgb, alpha=255, letter_gap=1):
        """Draws crisp 5x7 pixel bitmap text."""
        r, g, b = rgb
        cx = x0
        for ch in text:
            glyph = SMALL_GLYPHS.get(ch, SMALL_GLYPHS[" "])
            gw = len(glyph[0])
            for gy, line in enumerate(glyph):
                for gx, bit in enumerate(line):
                    if bit == "#":
                        # Crisp 1-unit drop shadow
                        cv.fill_rect(
                            cx + gx * px_size + px_size,
                            y0 + gy * px_size + px_size,
                            px_size,
                            px_size,
                            (4, 10, 20, int(alpha * 0.70)),
                        )
                        cv.fill_rect(
                            cx + gx * px_size,
                            y0 + gy * px_size,
                            px_size,
                            px_size,
                            (r, g, b, alpha),
                        )
            cx += (gw + letter_gap) * px_size
        return cx - x0 - letter_gap * px_size


    def draw_pixel_prism_rule(cv, x0, y0, total_w, seg_w, seg_h, gap=2):
        """Draws a segmented 5-color Ringo prism pixel divider bar."""
        count = max(5, (total_w + gap) // (seg_w + gap))
        for i in range(count):
            t = i / max(1, count - 1) * (len(PRISM_BANDS) - 1)
            b_idx = min(len(PRISM_BANDS) - 2, int(t))
            rgb = lerp_rgb(PRISM_BANDS[b_idx], PRISM_BANDS[b_idx + 1], t - b_idx)
            cv.fill_rect(x0 + i * (seg_w + gap), y0, seg_w, seg_h, (rgb[0], rgb[1], rgb[2], 235))


    def build_header_logo(w=580, h=144, cell=6, small_px=2):
        """Builds the pixel-art Ringo emblem + 'Ringo OS' + 'INTERACTIVE INSTALLER' lockup."""
        cv = Canvas(w, h, (0, 0, 0, 0))

        emblem_px = 20 * cell
        # Measure wordmark width (57 cells with tight 3-cell space before "OS")
        word_w = 57 * cell
        gap_ew = cell * 4
        total_w = emblem_px + gap_ew + word_w
        start_x = (w - total_w) // 2
        emblem_y = (h - emblem_px) // 2

        # Subtle pixel-dithered aura behind the emblem
        aura_macro = max(4, cell)
        ecx = start_x + emblem_px // 2
        ecy = emblem_y + emblem_px // 2
        rad = emblem_px * 0.68
        for gy in range(0, h, aura_macro):
            for gx in range(0, start_x + emblem_px + aura_macro * 3, aura_macro):
                d = math.hypot((gx + aura_macro * 0.5) - ecx, (gy + aura_macro * 0.5) - ecy)
                strength = max(0.0, 1.0 - d / rad) ** 1.5
                if strength > 0.08:
                    bt = (BAYER4[(gy // aura_macro) & 3][(gx // aura_macro) & 3] + 0.5) / 16.0
                    if strength > bt:
                        rgb = (0x0A, 0x84, 0xFF) if strength > 0.45 else (0x29, 0xFF, 0xE3)
                        cv.fill_rect(gx, gy, aura_macro, aura_macro, (rgb[0], rgb[1], rgb[2], 42))

        # Crisp 20x20 Ringo pixel emblem
        draw_emblem(cv, start_x, emblem_y, cell=cell, gap=1, alpha=255, shadow=True)

        # Chunky pixel-tile "Ringo OS" title
        wx = start_x + emblem_px + gap_ew
        wy = emblem_y + max(6, cell * 2 - 2)
        actual_w = draw_big_pixel_wordmark(cv, wx, wy, cell=cell, gap=1)

        # Segmented pixel prism divider bar directly below the 'g' descender
        rule_y = wy + 13 * cell + max(4, cell - 1)
        draw_pixel_prism_rule(cv, wx, rule_y, actual_w, seg_w=max(6, cell * 2), seg_h=max(3, cell // 2 + 1), gap=2)

        # Crisp 5x7 pixel subtitle: "INTERACTIVE INSTALLER"
        sub_text = "INTERACTIVE INSTALLER"
        sub_w = (len(sub_text) * 6 - 1) * small_px
        sub_x = wx + (actual_w - sub_w) // 2
        sub_y = rule_y + max(7, cell + 3)
        # Flanking aqua / violet pixel diamonds when space permits
        dia_y = sub_y + 2 * small_px
        if sub_x - 5 * small_px >= wx:
            draw_pixel_sparkle(cv, sub_x - 5 * small_px, dia_y, small_px, (0x29, 0xFF, 0xE3), 215)
            draw_pixel_sparkle(cv, sub_x + sub_w + 4 * small_px, dia_y, small_px, (0x89, 0x66, 0xFF), 215)
        draw_small_pixel_text(cv, sub_text, sub_x, sub_y, small_px, (0xA8, 0xC0, 0xE2), alpha=245, letter_gap=1)

        return cv


    # 1. UEFI GRUB2 Header Logo (580x144)
    logo_cv = build_header_logo(w=580, h=144, cell=6, small_px=2)
    logo_cv.save_png(out_dir / "logo.png")

    # 2. UEFI GRUB2 Pixel-Art Background (1920x1080)
    bg_cv = build_pixel_background(1920, 1080, macro=8, is_bios=False)
    bg_cv.save_png(out_dir / "background.png")

    # 3. EFI Fallback Splash (1920x1080) — pixel background + top-centered pixel logo
    efi_cv = build_pixel_background(1920, 1080, macro=8, is_bios=False)
    efi_cv.blit(logo_cv, (1920 - logo_cv.w) // 2, 54)
    efi_cv.save_png(out_dir / "efi-splash.png")

    # 4. Legacy BIOS ISOLINUX Splash (800x600) — pixel background + pixel logo + pixel-stepped menu box
    bios_cv = build_pixel_background(800, 600, macro=5, is_bios=True)
    bios_logo = build_header_logo(w=480, h=124, cell=5, small_px=2)
    bios_cv.blit(bios_logo, (800 - bios_logo.w) // 2, 14)
    draw_pixel_bevel_panel(
        bios_cv,
        x0=44,
        y0=148,
        w=712,
        h=334,
        step=2,
        fill=(0x0C, 0x18, 0x2A, 212),
        border=(0x3B, 0x64, 0x96, 200),
        inner_hi=(0x63, 0xE0, 0xFF, 85),
        corner_accent=(0x29, 0xFF, 0xE3, 210),
    )
    bios_cv.save_png(out_dir / "bios-splash.png")

    # 5. GRUB2 Installer Menu Icon (42x32) — razor-sharp 5-color Ringo pixel emblem
    icon_cv = Canvas(42, 32, (0, 0, 0, 0))
    # 20x20 grid at 1px -> centered in 42x32 at x=11, y=6? Use crisp 1.4x? Better: integer 1px is small,
    # 30x30 fits in 32px height -> resample 20x20 to 30x30 nearest-neighbor crisp pixels!
    for py in range(30):
        sr = (py * 20) // 30
        line = EMBLEM_GRID[sr]
        for px in range(30):
            sc = (px * 20) // 30
            ch = line[sc]
            if ch in PALETTE:
                rgb = PALETTE[ch]
                icon_cv.blend_px(6 + px, 1 + py, rgb[0], rgb[1], rgb[2], 255)
    icon_cv.save_png(out_dir / "icon-installer.png")

    # 6. GRUB2 9-slice Pixel-Stepped Boot Menu Panel (42x42 -> 14px edges)
    menu_sheet = Canvas(42, 42, (0, 0, 0, 0))
    draw_pixel_bevel_panel(
        menu_sheet,
        x0=0,
        y0=0,
        w=42,
        h=42,
        step=2,
        fill=(0x0C, 0x18, 0x2A, 228),
        border=(0x3A, 0x64, 0x96, 215),
        inner_hi=(0x63, 0xE0, 0xFF, 90),
        corner_accent=(0x29, 0xFF, 0xE3, 220),
    )
    menu_sheet.slice_9patch(slices_dir, "boot_menu", 14, 14)

    # 7. GRUB2 9-slice Pixel-Stepped Selected Row Bar (42x36 -> 10px L/R, 4px T/B to prevent row overlap)
    sel_sheet = Canvas(42, 36, (0, 0, 0, 0))
    # Pixel-stepped 2px chamfer selection fill with horizontal Ringo blue->indigo gradient
    for y in range(36):
        inset = 2 if (y < 2 or y >= 34) else 0
        for x in range(inset, 42 - inset):
            t = x / 41.0
            rgb = lerp_rgb((0x0A, 0x84, 0xFF), (0x5B, 0x76, 0xFF), t)
            a = int(128 - 32 * t)
            sel_sheet.blend_px(x, y, rgb[0], rgb[1], rgb[2], a)
    # Crisp 1px bright cyan-blue pixel outline
    sel_sheet.fill_rect(2, 0, 38, 1, (0x63, 0xE0, 0xFF, 215))
    sel_sheet.fill_rect(2, 35, 38, 1, (0x58, 0xAB, 0xFF, 195))
    sel_sheet.fill_rect(0, 2, 1, 32, (0x29, 0xFF, 0xE3, 220))
    sel_sheet.fill_rect(41, 2, 1, 32, (0x5B, 0x76, 0xFF, 195))
    for cx, cy in ((1, 1), (40, 1), (1, 34), (40, 34)):
        sel_sheet.fill_rect(cx, cy, 1, 1, (0x63, 0xE0, 0xFF, 210))
    # Left chunky 4px bright aqua pixel cursor bar
    sel_sheet.fill_rect(2, 4, 4, 28, (0x29, 0xFF, 0xE3, 255))
    sel_sheet.slice_9patch(slices_dir, "select", 10, 4)

    # 8. GRUB2 9-slice Pixel-Stepped Terminal Box (42x42 -> 12px edges)
    term_sheet = Canvas(42, 42, (0, 0, 0, 0))
    draw_pixel_bevel_panel(
        term_sheet,
        x0=0,
        y0=0,
        w=42,
        h=42,
        step=2,
        fill=(0x07, 0x10, 0x1C, 242),
        border=(0x2F, 0x52, 0x7D, 225),
        inner_hi=(0x19, 0xD1, 0xFF, 70),
        corner_accent=(0x19, 0xD1, 0xFF, 190),
    )
    term_sheet.slice_9patch(slices_dir, "terminal", 12, 12)

    # 9. Plymouth Segmented Pixel Progress Bar (320x16)
    track_cv = Canvas(320, 16, (0, 0, 0, 0))
    draw_pixel_bevel_panel(
        track_cv,
        x0=0,
        y0=0,
        w=320,
        h=16,
        step=2,
        fill=(0x10, 0x20, 0x36, 210),
        border=(0x38, 0x5F, 0x8F, 215),
        inner_hi=(0x63, 0xE0, 0xFF, 55),
        corner_accent=(0x29, 0xFF, 0xE3, 180),
    )
    # Empty pixel segment slots inside track
    for sx in range(6, 314, 12):
        track_cv.fill_rect(sx, 4, 8, 8, (0x1B, 0x33, 0x52, 120))
    track_cv.save_png(out_dir / "plymouth-progress-track.png")

    fill_cv = Canvas(320, 16, (0, 0, 0, 0))
    seg_xs = list(range(6, 314, 12))
    for idx, sx in enumerate(seg_xs):
        t = idx / max(1, len(seg_xs) - 1) * (len(PRISM_BANDS) - 1)
        b_idx = min(len(PRISM_BANDS) - 2, int(t))
        rgb = lerp_rgb(PRISM_BANDS[b_idx], PRISM_BANDS[b_idx + 1], t - b_idx)
        spec = lerp_rgb(PRISM_SPEC[b_idx], PRISM_SPEC[b_idx + 1], t - b_idx)
        fill_cv.fill_rect(sx, 4, 8, 8, (rgb[0], rgb[1], rgb[2], 255))
        fill_cv.fill_rect(sx, 4, 8, 2, (spec[0], spec[1], spec[2], 255))
    fill_cv.save_png(out_dir / "plymouth-progress-fill.png")
  '';

  # Base generated pixel-art PNG bundle (reused by grubTheme, efiSplashImage, biosSplashImage, plymouthTheme).
  generatedAssets = pkgs.runCommand "ringo-installer-boot-assets" {
    nativeBuildInputs = [
      pkgs.python3
    ];
  } ''
    mkdir -p "$out"
    python3 ${genAssetsScript} ${emblemGrid} "$out"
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

    # Main installer entry icon = razor-sharp 5-color Ringo pixel emblem.
    cp ${generatedAssets}/icon-installer.png "$out/icons/installer.png"

    # Re-color auxiliary Breeze boot-menu SVG icons from nixos-grub2-theme for dark Ringo pixel theme.
    for svg in ${pkgs.nixos-grub2-theme}/icons/*.svg; do
      name="$(basename "$svg" .svg)"
      if [ "$name" = "installer" ]; then
        continue
      fi
      sed -e 's/#4d4d4d/#d4e2f4/gI' -e 's/#232627/#d4e2f4/gI' "$svg" > "$TMPDIR/$name.svg"
      rsvg-convert --width 42 --height 32 "$TMPDIR/$name.svg" > "$out/icons/$name.png"
    done

    # Crisp pixel monospace font (Departure Mono) for GRUB2 menu entries & hints.
    grub-mkfont -s 17    -n "Ringo Pixel" "${departureMonoOtf}" -o "$out/ringo-pixel-regular-17.pf2"
    grub-mkfont -s 17 -b -n "Ringo Pixel" "${departureMonoOtf}" -o "$out/ringo-pixel-bold-17.pf2"
    grub-mkfont -s 13    -n "Ringo Pixel" "${departureMonoOtf}" -o "$out/ringo-pixel-small-13.pf2"

    cat > "$out/theme.txt" <<'EOF'
# Ringo OS Installer — GRUB2 UEFI Pixel Prism Theme
title-text: ""
title-font: "Ringo Pixel Bold 17"
title-color: "#f3f4f8"

desktop-image: "background.png"
desktop-image-scale-method: "stretch"
desktop-color: "#0d1a2a"

message-font: "Ringo Pixel Regular 13"
message-color: "#9fb4d4"

terminal-font: "Unifont Regular"
terminal-box: "terminal_*.png"
terminal-border: "12"

+ image {
  top = 4%
  left = 50%-290
  width = 580
  height = 144
  file = "logo.png"
}

+ boot_menu {
  left = 50%-430
  width = 860
  top = 4%+164
  height = 100%-4%-164-13%

  item_font = "Ringo Pixel Regular 17"
  item_color = "#d4e2f4"
  item_height = 42
  item_icon_space = 16
  item_spacing = 12
  item_padding = 14

  selected_item_font = "Ringo Pixel Bold 17"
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
  font = "Ringo Pixel Regular 13"
  text_color = "#f3f4f8"
  text = "@TIMEOUT_NOTIFICATION_MIDDLE@"

  border_color = "#3a6496"
  bg_color = "#0c182a"
  fg_color = "#0a84ff"
}

+ label {
  top = 96%
  left = 0
  width = 100%
  align = "center"
  font = "Ringo Pixel Regular 13"
  color = "#8fa4c8"
  text = "UP/DOWN SELECT   *   ENTER BOOT   *   E EDIT   *   T TEXT MODE"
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
Description=Ringo OS Installer pixel dark prism boot splash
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
