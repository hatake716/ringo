use crate::categories::{
    attribute_store, clean_category, collect_all, has_work, journal_info, local_state_info,
    Collected, Context, Item,
};
use crate::cli::{
    parse_args, selection, Args, CategoryGroup, CategoryMeta, CommandMode, ParseOutcome,
    CATEGORIES, EXEC_ORDER,
};
use crate::proc_mounts::free_space;
use crate::util::{
    age_text, disp_width, format_commas, human, pad, realpath_best_effort, run_sudo_validate,
    sudo_path, wrap,
};
use chrono::{Local, TimeZone};
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, Write};

const INDENT: &str = "                     ";

fn title_width() -> usize {
    CATEGORIES
        .iter()
        .map(|c| disp_width(c.title))
        .max()
        .unwrap_or(0)
        + 2
}

pub fn row(cid: &str, mark: &str, title: &str, count: &str, size: &str) -> String {
    let tw = title_width();
    format!(
        "  {}{}{}{}  {}",
        pad(cid, 14, false),
        pad(mark, 5, false),
        pad(title, tw, false),
        pad(count, 12, true),
        pad(size, 14, true),
    )
    .trim_end()
    .to_string()
}

fn size_cell(cat: &CategoryMeta, col: &Collected) -> String {
    if col.error.is_some() {
        return "-".to_string();
    }
    let approx = matches!(cat.id, "nix-garbage" | "profile-gens" | "system-gens");
    let prefix = if approx && col.total() > 0 { "約 " } else { "" };
    format!("{prefix}{}", human(col.total()))
}

fn count_cell(cat: &CategoryMeta, col: &Collected) -> String {
    if col.error.is_some() {
        return "-".to_string();
    }
    if cat.id == "docker" {
        return String::new();
    }
    format!("{} {}", format_commas(col.n()), col.unit)
}

fn relevant_mounts(ctx: &Context, results: &HashMap<&'static str, Collected>) -> Vec<String> {
    let mut mps: BTreeSet<String> = BTreeSet::new();
    mps.insert("/".to_string());
    mps.insert(ctx.mount_of(&ctx.home.to_string_lossy()));
    for col in results.values() {
        for item in &col.items {
            if let Some(ref p) = item.path {
                let real = realpath_best_effort(p);
                mps.insert(ctx.mount_of(&real.to_string_lossy()));
            }
        }
    }
    let mut vec: Vec<String> = mps.into_iter().collect();
    vec.sort_by(|a, b| (a != "/").cmp(&(b != "/")).then_with(|| a.cmp(b)));
    vec
}

fn format_timestamp(now: f64) -> String {
    let secs = now as i64;
    match Local.timestamp_opt(secs, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => "1970-01-01 00:00".to_string(),
    }
}

fn print_header(
    ctx: &Context,
    results: &HashMap<&'static str, Collected>,
    what: &str,
    out: &mut dyn Write,
) {
    let stamp = format_timestamp(ctx.now);
    let _ = writeln!(out, "cleanup-temp  {stamp}  {what}");
    let spaces = free_space(&relevant_mounts(ctx, results));
    if !spaces.is_empty() {
        let parts: Vec<String> = spaces
            .into_iter()
            .map(|(mp, (free, total))| format!("{mp} {} / {}", human(free), human(total)))
            .collect();
        let _ = writeln!(out, "空き容量  {}", parts.join("    "));
    }
}

fn print_rows(
    ctx: &Context,
    cats: &[&'static CategoryMeta],
    results: &HashMap<&'static str, Collected>,
    details: bool,
    out: &mut dyn Write,
) {
    for cat in cats {
        let Some(col) = results.get(cat.id) else {
            continue;
        };
        let _ = writeln!(
            out,
            "{}",
            row(
                cat.id,
                if cat.sudo { "sudo" } else { "" },
                cat.title,
                &count_cell(cat, col),
                &size_cell(cat, col),
            )
        );
        if let Some(ref err) = col.error {
            let _ = writeln!(out, "{INDENT}集計できない: {err}");
        }
        if cat.id == "nix-garbage" && col.error.is_none() && col.share > 0 {
            let _ = writeln!(
                out,
                "{INDENT}うち到達不能 {} + 消すディレクトリの中の result リンクが抱えていた分 {}",
                human(col.direct()),
                human(col.share)
            );
        }
        for note in &col.notes {
            let _ = writeln!(out, "{INDENT}{note}");
        }
        if details && !col.items.is_empty() {
            let mut sorted: Vec<&Item> = col.items.iter().collect();
            sorted.sort_by(|a, b| b.size.cmp(&a.size));
            for item in sorted.iter().take(15) {
                let where_str = item
                    .path
                    .as_deref()
                    .map(|p| ctx.short(p))
                    .unwrap_or_else(|| item.label.clone());
                let _ = writeln!(
                    out,
                    "{INDENT}{}  {}  {where_str}",
                    pad(&human(item.size), 10, true),
                    pad(&age_text(ctx.now, item.mtime), 8, true),
                );
            }
            if col.items.len() > 15 {
                let _ = writeln!(
                    out,
                    "{INDENT}… ほか {} {}",
                    format_commas(col.items.len() - 15),
                    col.unit
                );
            }
        }
    }
}

fn print_skipped(
    ctx: &Context,
    cats: &[&'static CategoryMeta],
    results: &HashMap<&'static str, Collected>,
    details: bool,
    out: &mut dyn Write,
) {
    let mut lines = Vec::new();
    for cat in cats {
        let Some(col) = results.get(cat.id) else {
            continue;
        };
        if col.skipped.is_empty() {
            continue;
        }
        let mut group_order: Vec<(String, String)> = Vec::new();
        let mut group_map: HashMap<(String, String), Vec<&Item>> = HashMap::new();
        for item in &col.skipped {
            let key = (
                item.extra.app.clone().unwrap_or_default(),
                item.extra
                    .reason
                    .clone()
                    .unwrap_or_else(|| "?".to_string()),
            );
            if !group_map.contains_key(&key) {
                group_order.push(key.clone());
            }
            group_map.entry(key).or_default().push(item);
        }

        let mut groups: Vec<((String, String), u64, usize)> = group_order
            .into_iter()
            .map(|k| {
                let items = &group_map[&k];
                let sum_sz: u64 = items.iter().map(|i| i.size).sum();
                let len = items.len();
                (k, sum_sz, len)
            })
            .collect();
        groups.sort_by(|a, b| b.1.cmp(&a.1));

        let parts: Vec<String> = groups
            .into_iter()
            .map(|((app, reason), sum_sz, count)| {
                let sz_str = human(sum_sz);
                if !app.is_empty() {
                    format!("{app} {sz_str} ({reason})")
                } else {
                    format!("{reason} {} {} {sz_str}", format_commas(count), col.unit)
                }
            })
            .collect();
        lines.push(format!("  {}{}", pad(cat.id, 14, false), parts.join("、")));

        if details {
            let mut sorted: Vec<&Item> = col.skipped.iter().collect();
            sorted.sort_by(|a, b| b.size.cmp(&a.size));
            for item in sorted.into_iter().take(10) {
                let where_str = item
                    .path
                    .as_deref()
                    .map(|p| ctx.short(p))
                    .unwrap_or_else(|| item.label.clone());
                let reason = item.extra.reason.as_deref().unwrap_or("");
                lines.push(format!(
                    "{INDENT}{}  {reason}  {where_str}",
                    pad(&human(item.size), 10, true)
                ));
            }
        }
    }

    if !lines.is_empty() {
        let _ = writeln!(out, "\n今回は対象外 (使用中・新しいなど)");
        let _ = writeln!(out, "{}", lines.join("\n"));
    }
}

pub fn print_list(out: &mut dyn Write) {
    let groups = [
        (CategoryGroup::Default, "既定の対象 (cleanup-temp clean で削除)"),
        (CategoryGroup::Optional, "要確認の対象 (--with <名前> で追加)"),
    ];
    for (group, heading) in groups {
        let _ = writeln!(out, "{heading}");
        for cat in CATEGORIES {
            if cat.group != group {
                continue;
            }
            let sudo_tag = if cat.sudo { " (sudo)" } else { "" };
            let _ = writeln!(out, "  {}{sudo_tag} — {}", cat.id, cat.title);
            for line in wrap(cat.rule, 74) {
                let _ = writeln!(out, "      {line}");
            }
        }
        let _ = writeln!(out);
    }
}

fn print_report(
    ctx: &Context,
    cats: &[&'static CategoryMeta],
    results: &HashMap<&'static str, Collected>,
    extra_info: Vec<String>,
    details: bool,
    out: &mut dyn Write,
) {
    print_header(ctx, results, "集計のみ (何も削除していません)", out);
    let defaults: Vec<&'static CategoryMeta> = cats
        .iter()
        .copied()
        .filter(|c| c.group == CategoryGroup::Default)
        .collect();
    let optional: Vec<&'static CategoryMeta> = cats
        .iter()
        .copied()
        .filter(|c| c.group == CategoryGroup::Optional)
        .collect();

    if !defaults.is_empty() {
        let _ = writeln!(out, "\n既定の対象 (cleanup-temp clean で削除)");
        print_rows(ctx, &defaults, results, details, out);
        let subtotal: u64 = defaults
            .iter()
            .filter_map(|c| results.get(c.id))
            .filter(|col| col.error.is_none())
            .map(|col| col.total())
            .sum();
        let _ = writeln!(out, "{}", row("小計", "", "", "", &format!("約 {}", human(subtotal))));
    }
    if !optional.is_empty() {
        let _ = writeln!(out, "\n要確認の対象 (--with <名前> を付けたときだけ削除)");
        print_rows(ctx, &optional, results, details, out);
    }
    print_skipped(ctx, cats, results, details, out);

    let mut info: Vec<String> = Vec::new();
    for c in cats {
        if let Some(col) = results.get(c.id) {
            info.extend(col.info.iter().cloned());
        }
    }
    info.extend(extra_info);
    if !info.is_empty() {
        let _ = writeln!(out, "\n参考 (このコマンドでは消さない)");
        for line in info {
            let _ = writeln!(out, "  ・{line}");
        }
    }
    let _ = writeln!(
        out,
        "\n削除するには  cleanup-temp clean               (既定の対象。確認してから消す)"
    );
    let _ = writeln!(
        out,
        "              cleanup-temp clean --with profile-gens,docker  (要確認の対象も足す)"
    );
    let _ = writeln!(
        out,
        "判定の規則は  cleanup-temp --list    内訳は  cleanup-temp --details"
    );
}

fn ensure_sudo(out: &mut dyn Write) -> bool {
    if sudo_path().is_none() {
        return false;
    }
    let _ = writeln!(
        out,
        "sudo が要る対象があります。パスワードを尋ねることがあります。"
    );
    let _ = out.flush();
    run_sudo_validate()
}

#[allow(clippy::too_many_arguments)]
fn run_clean(
    ctx: &mut Context,
    args: &Args,
    cats: &[&'static CategoryMeta],
    mut results: HashMap<&'static str, Collected>,
    stdin: &mut dyn BufRead,
    stdin_is_tty: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let path_ids: Vec<&str> = cats
        .iter()
        .filter(|c| c.removes_paths)
        .map(|c| c.id)
        .collect();
    let gen_ids: Vec<&str> = cats
        .iter()
        .filter(|c| c.id == "profile-gens" || c.id == "system-gens")
        .map(|c| c.id)
        .collect();
    attribute_store(ctx, &mut results, &path_ids, &gen_ids, true);

    let mut work: Vec<&'static CategoryMeta> = cats
        .iter()
        .copied()
        .filter(|c| {
            results
                .get(c.id)
                .map(|col| col.error.is_none() && has_work(c.id, col))
                .unwrap_or(false)
        })
        .collect();

    print_header(ctx, &results, "削除の計画", out);
    let _ = writeln!(out);
    print_rows(ctx, cats, &results, args.details, out);
    print_skipped(ctx, cats, &results, args.details, out);

    if work.is_empty() {
        let _ = writeln!(out, "\n削除するものはありません。");
        return 0;
    }

    let total: u64 = work
        .iter()
        .filter_map(|c| results.get(c.id))
        .map(|col| col.total())
        .sum();
    let _ = writeln!(
        out,
        "\n合計 約 {} (Nix の分はストアパスの大きさからの見積もり)",
        human(total)
    );

    let work_ids: BTreeSet<&str> = work.iter().map(|c| c.id).collect();
    if work_ids.contains("profile-gens")
        && !work_ids.contains("nix-garbage")
        && !work_ids.contains("system-gens")
    {
        let _ = writeln!(
            out,
            "※ nix-garbage を含めないので、世代を消した分のストアの回収は週次の nix-gc まで持ち越す"
        );
    }

    if !args.yes {
        if !stdin_is_tty {
            let _ = out.flush();
            let _ = writeln!(
                err,
                "確認できないので中止しました (端末でないとき削除するには --yes)。"
            );
            return 2;
        }
        let _ = write!(out, "削除しますか? [y/N]: ");
        let _ = out.flush();
        let mut line = String::new();
        let _ = stdin.read_line(&mut line);
        let answer = line.trim().to_ascii_lowercase();
        if answer != "y" && answer != "yes" {
            let _ = writeln!(out, "中止しました。");
            return 0;
        }
    }

    if work.iter().any(|c| c.sudo) && !ensure_sudo(out) {
        let _ = writeln!(err, "sudo が使えないので、sudo が要る対象は飛ばします。");
        work.retain(|c| !c.sudo);
    }

    ctx.refresh();
    ctx.warm_caches(work.iter().any(|c| c.id == "app-cache"));

    let mps = relevant_mounts(ctx, &results);
    let before = free_space(&mps);

    let _ = writeln!(out, "\n削除の結果");
    let mut failed = false;
    for &cid in EXEC_ORDER {
        if !work.iter().any(|c| c.id == cid) {
            continue;
        }
        let Some(col) = results.get(cid) else {
            continue;
        };
        let outcome = clean_category(ctx, cid, col, out);
        let note = if outcome.message.is_empty() {
            String::new()
        } else {
            format!(" ({})", outcome.message)
        };
        let _ = writeln!(
            out,
            "  {}{} {}  {}{note}",
            pad(cid, 14, false),
            format_commas(outcome.done),
            outcome.unit,
            human(outcome.freed),
        );
        if !outcome.skipped.is_empty() {
            let head: Vec<&str> = outcome.skipped.iter().take(3).map(String::as_str).collect();
            let more = if outcome.skipped.len() > 3 { " …" } else { "" };
            let _ = writeln!(
                out,
                "{}飛ばした {} 件: {}{more}",
                " ".repeat(16),
                format_commas(outcome.skipped.len()),
                head.join("、"),
            );
        }
        for e in outcome.errors.iter().take(5) {
            let _ = writeln!(out, "{}失敗: {e}", " ".repeat(16));
        }
        if !outcome.errors.is_empty() {
            failed = true;
        }
    }

    let after_map: HashMap<String, (u64, u64)> = free_space(&mps).into_iter().collect();
    let _ = writeln!(out, "\n空き容量の変化");
    for (mp, (free0, _total)) in before {
        let free1 = after_map.get(&mp).map(|&(f, _)| f).unwrap_or(free0);
        let sign = if free1 >= free0 { "+" } else { "-" };
        let diff = free1.abs_diff(free0);
        let _ = writeln!(
            out,
            "  {}{} → {} ({sign}{})",
            pad(&mp, 14, false),
            human(free0),
            human(free1),
            human(diff),
        );
    }

    if failed {
        1
    } else {
        0
    }
}

pub fn run_with_io(
    argv: &[&str],
    ctx: &mut Context,
    stdin: &mut dyn BufRead,
    stdin_is_tty: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(ParseOutcome::Help(text)) => {
            let _ = write!(out, "{text}");
            return 0;
        }
        Err(ParseOutcome::Error(msg)) => {
            let _ = writeln!(err, "{msg}");
            return 2;
        }
    };

    if args.list {
        print_list(out);
        return 0;
    }

    ctx.min_age_days = args.min_age;
    ctx.keep_generations = args.keep_generations;
    let cats = selection(&args);
    ctx.say("集計中 (Nix ストアの見積もりに数十秒かかる)", err);

    if args.command == CommandMode::Report {
        // Warm shared caches once on the main pool before parallelizing categories + extra info.
        let need_flatpak = cats.iter().any(|c| c.id == "app-cache");
        ctx.warm_caches(need_flatpak);

        if ctx.progress {
            for cat in &cats {
                ctx.say(&format!("{}: {}", cat.id, cat.title), err);
            }
        }

        let include_journal = ctx.include_journal_info;
        let (mut results, (local_info, j_info)) = rayon::join(
            || {
                use crate::categories::collect_category;
                use rayon::prelude::*;
                let pairs: Vec<(&'static str, Collected)> = cats
                    .par_iter()
                    .map(|cat| (cat.id, collect_category(ctx, cat.id)))
                    .collect();
                pairs.into_iter().collect::<HashMap<&'static str, Collected>>()
            },
            || {
                rayon::join(
                    || local_state_info(ctx),
                    || {
                        if include_journal {
                            journal_info()
                        } else {
                            Vec::new()
                        }
                    },
                )
            },
        );

        let path_ids: Vec<&str> = cats
            .iter()
            .filter(|c| c.group == CategoryGroup::Default && c.removes_paths)
            .map(|c| c.id)
            .collect();
        let gen_ids: Vec<&str> = cats
            .iter()
            .filter(|c| c.id == "profile-gens" || c.id == "system-gens")
            .map(|c| c.id)
            .collect();
        attribute_store(ctx, &mut results, &path_ids, &gen_ids, false);

        let mut extra_info = local_info;
        extra_info.extend(j_info);
        print_report(ctx, &cats, &results, extra_info, args.details, out);
        return 0;
    }

    let results = collect_all(ctx, &cats, err);
    run_clean(ctx, &args, &cats, results, stdin, stdin_is_tty, out, err)
}
