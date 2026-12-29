//! Top banner rendering: 20×20 unbitten Ringo emblem + large "Ringo" block wordmark.
//!
//! Uses the exact 20×20 grid SSOT (`ringo-emblem-grid.txt`) and the official 5-color
//! Ringo prism palette (`#29ffe3`, `#19d1ff`, `#0a84ff`, `#5b76ff`, `#8966ff` + speculars).
//! Automatically uses 24-bit TrueColor on Wayland/modern terminals (`foot`, `ringo-terminal`,
//! xterm) and falls back gracefully to 16-color ANSI on raw Linux VT (`TERM=linux`).

const EMBLEM_GRID_RAW: &str = include_str!(concat!(env!("OUT_DIR"), "/ringo-emblem-grid.txt"));

#[derive(Clone, Copy)]
struct Rgb(u8, u8, u8);

const ACCENT: [Rgb; 5] = [
    Rgb(41, 255, 227),  // 0: Aqua Teal (#29ffe3)
    Rgb(25, 209, 255),  // 1: Sky Cyan (#19d1ff)
    Rgb(10, 132, 255),  // 2: macOS System Blue (#0a84ff)
    Rgb(91, 118, 255),  // 3: Indigo (#5b76ff)
    Rgb(137, 102, 255), // 4: Violet (#8966ff)
];
const SPECULAR: [Rgb; 5] = [
    Rgb(109, 255, 236), // A: Specular 1 (#6dffec)
    Rgb(99, 224, 255),  // B: Specular 2 (#63e0ff)
    Rgb(88, 171, 255),  // C: Specular 3 (#58abff)
    Rgb(143, 162, 255), // D: Specular 4 (#8fa2ff)
    Rgb(175, 151, 255), // E: Specular 5 (#af97ff)
];

// 9-row large geometric "Ringo" wordmark (exact width = 47 display columns per line).
const WORDMARK_LINES: [&str; 9] = [
    "███████╗  ██╗                                  ",
    "██╔═══██╗ ╚═╝                                  ",
    "██║   ██║ ██╗ ███████╗   ███████╗   ██████╗    ",
    "███████╔╝ ██║ ██╔═══██╗ ██╔═══██║  ██╔═══██╗   ",
    "██╔══██╗  ██║ ██║   ██║ ██║   ██║  ██║   ██║   ",
    "██║  ╚██╗ ██║ ██║   ██║ ╚███████║  ██║   ██║   ",
    "╚═╝   ╚═╝ ╚═╝ ╚═╝   ╚═╝  ╚════██║  ╚██████╔╝   ",
    "                         ██████╔╝   ╚═════╝    ",
    "                         ╚═════╝               ",
];

pub fn supports_truecolor() -> bool {
    if let Ok(ct) = std::env::var("COLORTERM") {
        let low = ct.to_ascii_lowercase();
        if low.contains("truecolor") || low.contains("24bit") {
            return true;
        }
    }
    match std::env::var("TERM") {
        Ok(term) => !term.starts_with("linux") && term != "dumb",
        Err(_) => false,
    }
}

fn fg_rgb(c: Rgb, truecolor: bool, fallback_ansi: &str) -> String {
    if truecolor {
        format!("\x1b[38;2;{};{};{}m", c.0, c.1, c.2)
    } else {
        format!("\x1b[{fallback_ansi}m")
    }
}

fn bg_rgb(c: Rgb, truecolor: bool, fallback_ansi: &str) -> String {
    if truecolor {
        format!("\x1b[48;2;{};{};{}m", c.0, c.1, c.2)
    } else {
        format!("\x1b[{fallback_ansi}m")
    }
}

fn is_specular(ch: char) -> bool {
    matches!(ch, 'A' | 'B' | 'C' | 'D' | 'E')
}

fn cell_rgb(ch: char) -> Option<Rgb> {
    match ch {
        '0' => Some(ACCENT[0]),
        '1' => Some(ACCENT[1]),
        '2' => Some(ACCENT[2]),
        '3' => Some(ACCENT[3]),
        '4' => Some(ACCENT[4]),
        'A' => Some(SPECULAR[0]),
        'B' => Some(SPECULAR[1]),
        'C' => Some(SPECULAR[2]),
        'D' => Some(SPECULAR[3]),
        'E' => Some(SPECULAR[4]),
        _ => None,
    }
}

fn cell_ansi_fg(ch: char) -> &'static str {
    match ch {
        '0' => "32",
        '1' => "33",
        '2' => "34",
        '3' => "31",
        '4' => "35",
        'A' => "92",
        'B' => "93",
        'C' => "96",
        'D' => "91",
        'E' => "95",
        _ => "37",
    }
}

fn cell_ansi_bg(ch: char) -> &'static str {
    match ch {
        '0' | 'A' => "42",
        '1' | 'B' => "43",
        '2' | 'C' => "44",
        '3' | 'D' => "41",
        '4' | 'E' => "45",
        _ => "40",
    }
}

pub fn render_emblem_lines(truecolor: bool) -> Vec<String> {
    let rows: Vec<Vec<char>> = EMBLEM_GRID_RAW
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.chars().collect())
        .collect();

    let mut out = Vec::with_capacity(rows.len() / 2);
    for pair in rows.chunks_exact(2) {
        let top = &pair[0];
        let bot = &pair[1];
        let mut line = String::new();
        for (&t, &b) in top.iter().zip(bot.iter()) {
            let ct = cell_rgb(t);
            let cb = cell_rgb(b);
            match (ct, cb) {
                (None, None) => {
                    line.push_str("\x1b[49m ");
                }
                (Some(c), None) => {
                    line.push_str(&fg_rgb(c, truecolor, cell_ansi_fg(t)));
                    line.push_str("\x1b[49m▀");
                }
                (None, Some(c)) => {
                    line.push_str(&fg_rgb(c, truecolor, cell_ansi_fg(b)));
                    line.push_str("\x1b[49m▄");
                }
                (Some(c1), Some(_c2)) if t == b => {
                    line.push_str(&fg_rgb(c1, truecolor, cell_ansi_fg(t)));
                    line.push_str("\x1b[49m█");
                }
                (Some(c1), Some(c2)) if is_specular(b) && !is_specular(t) => {
                    line.push_str(&fg_rgb(c2, truecolor, cell_ansi_fg(b)));
                    line.push_str(&bg_rgb(c1, truecolor, cell_ansi_bg(t)));
                    line.push('▄');
                }
                (Some(c1), Some(c2)) => {
                    line.push_str(&fg_rgb(c1, truecolor, cell_ansi_fg(t)));
                    line.push_str(&bg_rgb(c2, truecolor, cell_ansi_bg(b)));
                    line.push('▀');
                }
            }
        }
        line.push_str("\x1b[0m");
        out.push(line);
    }
    out
}

fn colorize_wordmark_row(row_idx: usize, line: &str, truecolor: bool) -> String {
    let band = (row_idx * ACCENT.len()) / WORDMARK_LINES.len();
    let main_color = ACCENT[band.min(ACCENT.len() - 1)];
    let main_ansi = ["32", "33", "34", "31", "35"][band.min(4)];
    let shadow_color = SPECULAR[band.min(SPECULAR.len() - 1)];
    let shadow_ansi = ["92", "93", "96", "91", "95"][band.min(4)];

    let mut out = String::new();
    for ch in line.chars() {
        match ch {
            '█' => {
                out.push_str(&fg_rgb(main_color, truecolor, main_ansi));
                out.push(ch);
            }
            '╔' | '╗' | '╚' | '╝' | '═' | '║' => {
                out.push_str(&fg_rgb(shadow_color, truecolor, shadow_ansi));
                out.push(ch);
            }
            _ => {
                out.push(ch);
            }
        }
    }
    out.push_str("\x1b[0m");
    out
}

pub fn prism_rule(width: usize, truecolor: bool) -> String {
    let segs = 5;
    let base = width / segs;
    let rem = width % segs;
    let ansi = ["32", "33", "34", "31", "35"];
    let mut s = String::new();
    for i in 0..segs {
        let len = base + usize::from(i < rem);
        if len == 0 {
            continue;
        }
        s.push_str(&fg_rgb(ACCENT[i], truecolor, ansi[i]));
        for _ in 0..len {
            s.push('─');
        }
    }
    s.push_str("\x1b[0m");
    s
}

/// Renders the full top header banner (Ringo Mark + giant "Ringo" wordmark + step bar).
pub fn render_banner(
    term_width: usize,
    step_num: Option<(usize, usize)>,
    subtitle: &str,
    truecolor: bool,
) -> String {
    let emblem = render_emblem_lines(truecolor);
    let inner_width = term_width.clamp(56, 92).saturating_sub(2);
    let border_fg = if truecolor {
        "\x1b[38;2;75;99;171m"
    } else {
        "\x1b[90m"
    };
    let white_bold = "\x1b[1;97m";
    let muted = if truecolor {
        "\x1b[38;2;153;158;169m"
    } else {
        "\x1b[37m"
    };
    let soft_accent = if truecolor {
        "\x1b[38;2;96;175;255m"
    } else {
        "\x1b[36m"
    };
    let rst = "\x1b[0m";

    let mut out = String::new();
    out.push_str(&format!(
        "{border_fg}╭{}╮{rst}\n",
        "─".repeat(inner_width)
    ));

    // Top macOS-style titlebar row inside banner
    let dots = format!(
        "{}● {}● {}●{rst}",
        fg_rgb(Rgb(255, 95, 86), truecolor, "31"),
        fg_rgb(Rgb(255, 189, 46), truecolor, "33"),
        fg_rgb(Rgb(39, 201, 63), truecolor, "32"),
    );
    let step_badge = match step_num {
        Some((cur, total)) => format!("Step {cur} / {total}"),
        None => "Ringo OS".to_string(),
    };
    let title_center = "Ringo OS Installer";
    let left_len = 5; // "● ● ●"
    let right_len = step_badge.chars().count();
    let center_len = title_center.chars().count();
    let total_used = 1 + left_len + center_len + right_len + 1;
    let (pad_l, pad_r) = if inner_width > total_used {
        let spare = inner_width - total_used;
        (spare / 2, spare - spare / 2)
    } else {
        (1, 1)
    };
    out.push_str(&format!(
        "{border_fg}│{rst} {dots}{}{white_bold}{title_center}{rst}{}{soft_accent}{step_badge}{rst} {border_fg}│{rst}\n",
        " ".repeat(pad_l),
        " ".repeat(pad_r)
    ));

    out.push_str(&format!(
        "{border_fg}│{rst}{}{border_fg}│{rst}\n",
        prism_rule(inner_width, truecolor)
    ));

    if inner_width >= 73 {
        // Side-by-side: 20-col Ringo Mark on left + 47-col giant "Ringo" wordmark on right
        let emblem_w = 20;
        let wordmark_w = 47;
        let gap = 3;
        let content_w = emblem_w + gap + wordmark_w;
        let margin_l = inner_width.saturating_sub(content_w) / 2;
        let margin_r = inner_width.saturating_sub(content_w + margin_l);

        for row in 0..emblem.len() {
            let right_part = if row < WORDMARK_LINES.len() {
                colorize_wordmark_row(row, WORDMARK_LINES[row], truecolor)
            } else {
                // Row 9 (bottom row aligned with emblem bottom): subtitle & 5-color swatches
                let mut sub = subtitle.to_string();
                let sub_chars = display_width(&sub);
                let swatches_w = 9; // "● ● ● ● ●"
                let swatch_str = format!(
                    "{}● {}● {}● {}● {}●{rst}",
                    fg_rgb(ACCENT[0], truecolor, "32"),
                    fg_rgb(ACCENT[1], truecolor, "33"),
                    fg_rgb(ACCENT[2], truecolor, "34"),
                    fg_rgb(ACCENT[3], truecolor, "31"),
                    fg_rgb(ACCENT[4], truecolor, "35"),
                );
                if sub_chars + 2 + swatches_w <= wordmark_w {
                    let pad = wordmark_w - sub_chars - swatches_w;
                    format!("{muted}{sub}{rst}{}{swatch_str}", " ".repeat(pad))
                } else {
                    sub = truncate_display(&sub, wordmark_w);
                    let pad = wordmark_w.saturating_sub(display_width(&sub));
                    format!("{muted}{sub}{rst}{}", " ".repeat(pad))
                }
            };
            out.push_str(&format!(
                "{border_fg}│{rst}{}{}{}{}{right_part}{}{border_fg}│{rst}\n",
                " ".repeat(margin_l),
                emblem[row],
                rst,
                " ".repeat(gap),
                " ".repeat(margin_r)
            ));
        }
    } else {
        // Narrow terminal fallback: stack emblem centered, then big "Ringo" centered
        for line in &emblem {
            let pad_l = inner_width.saturating_sub(20) / 2;
            let pad_r = inner_width.saturating_sub(20 + pad_l);
            out.push_str(&format!(
                "{border_fg}│{rst}{}{line}{rst}{}{border_fg}│{rst}\n",
                " ".repeat(pad_l),
                " ".repeat(pad_r)
            ));
        }
        let wm_w = 47;
        for (idx, &wm) in WORDMARK_LINES.iter().enumerate() {
            let colored = colorize_wordmark_row(idx, wm, truecolor);
            let pad_l = inner_width.saturating_sub(wm_w) / 2;
            let pad_r = inner_width.saturating_sub(wm_w + pad_l);
            out.push_str(&format!(
                "{border_fg}│{rst}{}{colored}{}{border_fg}│{rst}\n",
                " ".repeat(pad_l),
                " ".repeat(pad_r)
            ));
        }
    }

    // Bottom step progress indicator
    if let Some((cur, total)) = step_num {
        let mut dots_bar = String::new();
        for i in 1..=total {
            if i < cur {
                dots_bar.push_str(&format!("{}●{rst} ", fg_rgb(ACCENT[0], truecolor, "32")));
            } else if i == cur {
                dots_bar.push_str(&format!("{}◉{rst} ", fg_rgb(ACCENT[2], truecolor, "34")));
            } else {
                dots_bar.push_str(&format!("{border_fg}○{rst} "));
            }
        }
        let bar_w = total * 2;
        let pad_l = inner_width.saturating_sub(bar_w) / 2;
        let pad_r = inner_width.saturating_sub(bar_w + pad_l);
        out.push_str(&format!(
            "{border_fg}│{rst}{}{dots_bar}{}{border_fg}│{rst}\n",
            " ".repeat(pad_l),
            " ".repeat(pad_r)
        ));
    }

    out.push_str(&format!(
        "{border_fg}╰{}╯{rst}\n",
        "─".repeat(inner_width)
    ));
    out
}

/// Renders a compact 3-row header banner when the terminal viewport is very short (`term_rows < 26`).
pub fn render_compact_banner(
    term_width: usize,
    step_num: Option<(usize, usize)>,
    subtitle: &str,
    truecolor: bool,
) -> String {
    let inner_width = term_width.clamp(56, 92).saturating_sub(2);
    let border_fg = if truecolor {
        "\x1b[38;2;75;99;171m"
    } else {
        "\x1b[90m"
    };
    let white_bold = "\x1b[1;97m";
    let muted = if truecolor {
        "\x1b[38;2;153;158;169m"
    } else {
        "\x1b[37m"
    };
    let soft_accent = if truecolor {
        "\x1b[38;2;96;175;255m"
    } else {
        "\x1b[36m"
    };
    let rst = "\x1b[0m";

    let dots = format!(
        "{}● {}● {}●{rst}",
        fg_rgb(Rgb(255, 95, 86), truecolor, "31"),
        fg_rgb(Rgb(255, 189, 46), truecolor, "33"),
        fg_rgb(Rgb(39, 201, 63), truecolor, "32"),
    );
    let step_badge = match step_num {
        Some((cur, total)) => format!("Step {cur} / {total}"),
        None => "Ringo OS".to_string(),
    };
    let left_w = 5; // "● ● ●"
    let right_w = display_width(&step_badge);
    let title = "Ringo OS Installer";
    let title_w = display_width(title);
    let sep = " — ";
    let max_center_w = inner_width.saturating_sub(2 + left_w + 2 + right_w + 2);
    let (center_colored, center_w) =
        if !subtitle.is_empty() && title_w + 3 + display_width(subtitle) <= max_center_w {
            (
                format!("{white_bold}{title}{rst}{muted}{sep}{subtitle}{rst}"),
                title_w + 3 + display_width(subtitle),
            )
        } else {
            let t = truncate_display(title, max_center_w);
            let w = display_width(&t);
            (format!("{white_bold}{t}{rst}"), w)
        };
    let total_used = 1 + left_w + center_w + right_w + 1;
    let (pad_l, pad_r) = if inner_width > total_used {
        let spare = inner_width - total_used;
        (spare / 2, spare - spare / 2)
    } else {
        (1, 1)
    };

    let mut out = String::new();
    out.push_str(&format!(
        "{border_fg}╭{}╮{rst}\n",
        "─".repeat(inner_width)
    ));
    out.push_str(&format!(
        "{border_fg}│{rst} {dots}{}{center_colored}{}{soft_accent}{step_badge}{rst} {border_fg}│{rst}\n",
        " ".repeat(pad_l),
        " ".repeat(pad_r)
    ));
    out.push_str(&format!(
        "{border_fg}╰{}╯{rst}\n",
        "─".repeat(inner_width)
    ));
    out
}

/// Approximate terminal display column width (CJK wide chars count as 2).
pub fn display_width(s: &str) -> usize {
    s.chars()
        .map(|c| if is_wide_char(c) { 2 } else { 1 })
        .sum()
}

pub fn truncate_display(s: &str, max_cols: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in s.chars() {
        let w = if is_wide_char(c) { 2 } else { 1 };
        if used + w > max_cols {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

fn is_wide_char(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emblem_renders_ten_rows() {
        let lines = render_emblem_lines(true);
        assert_eq!(lines.len(), 10, "20x20 grid should render into 10 half-block rows");
    }

    #[test]
    fn wordmark_has_uniform_width() {
        for (i, line) in WORDMARK_LINES.iter().enumerate() {
            assert_eq!(
                line.chars().count(),
                47,
                "WORDMARK_LINES[{i}] must be 47 chars wide"
            );
        }
    }

    #[test]
    fn banner_renders_wide_and_narrow() {
        for (cols, tc) in [(88, true), (80, false), (64, true)] {
            let rendered = render_banner(cols, Some((1, 8)), "Ringo OS ターミナルインストーラー", tc);
            let stripped = strip_ansi(&rendered);
            assert!(stripped.contains("Ringo OS Installer"));
            assert!(stripped.contains("Step 1 / 8"));
            assert!(stripped.contains("███████╗"));
            let lines: Vec<&str> = stripped.lines().collect();
            let expected_w = display_width(lines[0]);
            for (i, line) in lines.iter().enumerate() {
                assert_eq!(
                    display_width(line),
                    expected_w,
                    "Line {i} width mismatch for cols={cols}: {line:?}"
                );
            }

            let compact = render_compact_banner(cols, Some((3, 8)), "Wi-Fi", tc);
            let compact_stripped = strip_ansi(&compact);
            let compact_lines: Vec<&str> = compact_stripped.lines().collect();
            assert_eq!(compact_lines.len(), 3);
            let compact_w = display_width(compact_lines[0]);
            for (i, line) in compact_lines.iter().enumerate() {
                assert_eq!(
                    display_width(line),
                    compact_w,
                    "Compact line {i} width mismatch for cols={cols}: {line:?}"
                );
            }
        }
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' && chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }
}
