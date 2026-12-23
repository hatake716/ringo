use crate::cli::{find_category, CategoryMeta};
use crate::fs_scan::{
    collect_depth2_same_dev_dirs, du_measure, find_chromium_caches, link_key, old_files_summary,
    remove_tree, top_prune_for, WALK_PRUNE,
};
use crate::nix_store::{
    current_generation, gc_roots, generation_links, keep_derivations, load_store_graph,
    parse_nix_gc, NixState,
};
use crate::proc_mounts::{read_mounts, ProcIndex};
use crate::util::{
    age_text, current_time_secs, format_commas, format_g, human, realpath_best_effort, run_cmd,
    run_sudo, short_path, which, DAY, MIB,
};
use rayon::prelude::*;
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct ItemExtra {
    pub app: Option<String>,
    pub app_dirs: Vec<PathBuf>,
    pub flatpak: Option<String>,
    pub reason: Option<String>,
    pub root: Option<PathBuf>,
    pub rel: Option<String>,
    pub profile: Option<PathBuf>,
    pub files: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub label: String,
    pub size: u64,
    pub mtime: f64,
    pub path: Option<PathBuf>,
    pub extra: ItemExtra,
}

impl Item {
    pub fn new(label: impl Into<String>, size: u64, mtime: f64, path: Option<PathBuf>) -> Self {
        Self {
            label: label.into(),
            size,
            mtime,
            path,
            extra: ItemExtra::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Collected {
    pub unit: String,
    pub items: Vec<Item>,
    pub skipped: Vec<Item>,
    pub info: Vec<String>,
    pub notes: Vec<String>,
    pub error: Option<String>,
    pub count: Option<usize>,
    pub share: u64,
}

impl Collected {
    pub fn with_unit(unit: &str) -> Self {
        Self {
            unit: unit.to_string(),
            ..Self::default()
        }
    }

    pub fn skip(&mut self, mut item: Item, reason: impl Into<String>) {
        item.extra.reason = Some(reason.into());
        self.skipped.push(item);
    }

    pub fn direct(&self) -> u64 {
        self.items.iter().map(|i| i.size).sum()
    }

    pub fn total(&self) -> u64 {
        self.direct().saturating_add(self.share)
    }

    pub fn n(&self) -> usize {
        self.count.unwrap_or(self.items.len())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub done: usize,
    pub freed: u64,
    pub unit: String,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
    pub message: String,
}

impl Outcome {
    pub fn with_unit(unit: &str) -> Self {
        Self {
            unit: unit.to_string(),
            ..Self::default()
        }
    }
}

pub struct Context {
    pub home: PathBuf,
    pub var_tmp: PathBuf,
    pub uid: u32,
    pub now: f64,
    pub min_age_days: f64,
    pub keep_generations: usize,
    pub proc_root: PathBuf,
    pub mountinfo: PathBuf,
    pub system_profiles: PathBuf,
    pub coredump_dir: PathBuf,
    pub nix_log_dir: PathBuf,
    pub nix_db_path: PathBuf,
    pub use_flatpak: bool,
    pub include_journal_info: bool,
    pub progress: bool,
    nix: OnceLock<Option<Arc<NixState>>>,
    procs: OnceLock<ProcIndex>,
    mounts: OnceLock<Vec<(String, String)>>,
    flatpak: OnceLock<HashSet<String>>,
}

impl Context {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            var_tmp: PathBuf::from("/var/tmp"),
            // SAFETY: getuid() has no failure mode on Linux.
            uid: unsafe { libc::getuid() },
            now: current_time_secs(),
            min_age_days: 7.0,
            keep_generations: 10,
            proc_root: PathBuf::from("/proc"),
            mountinfo: PathBuf::from("/proc/self/mountinfo"),
            system_profiles: PathBuf::from("/nix/var/nix/profiles"),
            coredump_dir: PathBuf::from("/var/lib/systemd/coredump"),
            nix_log_dir: PathBuf::from("/nix/var/log/nix/drvs"),
            nix_db_path: PathBuf::from("/nix/var/nix/db/db.sqlite"),
            use_flatpak: true,
            include_journal_info: true,
            progress: false,
            nix: OnceLock::new(),
            procs: OnceLock::new(),
            mounts: OnceLock::new(),
            flatpak: OnceLock::new(),
        }
    }

    pub fn procs(&self) -> &ProcIndex {
        self.procs.get_or_init(|| ProcIndex::build(&self.proc_root))
    }

    pub fn mounts(&self) -> &[(String, String)] {
        self.mounts
            .get_or_init(|| read_mounts(&self.mountinfo))
            .as_slice()
    }

    pub fn flatpak_running(&self) -> &HashSet<String> {
        self.flatpak.get_or_init(|| {
            let mut set = HashSet::new();
            if self.use_flatpak {
                if let Some(proc) =
                    run_cmd(&["flatpak", "ps", "--columns=application"], Duration::from_secs(30))
                {
                    if proc.success() {
                        for line in proc.stdout.lines() {
                            let s = line.trim();
                            if !s.is_empty() {
                                set.insert(s.to_string());
                            }
                        }
                    }
                }
            }
            set
        })
    }

    pub fn nix_state(&self) -> Option<&Arc<NixState>> {
        self.nix.get().and_then(|opt| opt.as_ref())
    }

    pub fn set_nix_state(&mut self, state: Arc<NixState>) {
        self.nix = OnceLock::new();
        let _ = self.nix.set(Some(state));
    }

    pub fn set_flatpak_running(&mut self, running: HashSet<String>) {
        self.flatpak = OnceLock::new();
        let _ = self.flatpak.set(running);
    }

    pub fn warm_caches(&self, need_flatpak: bool) {
        let _ = self.mounts();
        rayon::join(
            || {
                let _ = self.procs();
            },
            || {
                if need_flatpak {
                    let _ = self.flatpak_running();
                }
            },
        );
    }

    pub fn refresh(&mut self) {
        self.procs = OnceLock::new();
        self.mounts = OnceLock::new();
        self.flatpak = OnceLock::new();
        self.now = current_time_secs();
    }

    pub fn mount_inside(&self, path: &str) -> bool {
        let prefix = if path == "/" {
            "/".to_string()
        } else {
            format!("{path}/")
        };
        self.mounts()
            .iter()
            .any(|(mp, _)| mp == path || mp.starts_with(&prefix))
    }

    pub fn mount_of(&self, path: &str) -> String {
        let mut best = "/".to_string();
        for (mp, _) in self.mounts() {
            let trimmed = mp.trim_end_matches('/');
            let prefix = format!("{trimmed}/");
            if (path == mp || path.starts_with(&prefix)) && mp.len() > best.len() {
                best = mp.clone();
            }
        }
        best
    }

    pub fn short(&self, p: &Path) -> String {
        short_path(&self.home, p)
    }

    pub fn say(&self, text: &str, err: &mut dyn Write) {
        if self.progress {
            let _ = writeln!(err, "  … {text}");
            let _ = err.flush();
        }
    }
}

pub fn safety_reason(ctx: &Context, p: &Path, real_roots: &[PathBuf]) -> Option<String> {
    let meta = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some("既に無い".to_string()),
        Err(e) => return Some(format!("調べられない ({e})")),
    };
    let parent = p
        .parent()
        .map(realpath_best_effort)
        .unwrap_or_else(|| PathBuf::from("/"));
    if !real_roots
        .iter()
        .any(|r| parent == *r || parent.starts_with(r))
    {
        return Some("対象の場所の外".to_string());
    }
    let real = parent.join(p.file_name().unwrap_or_default());
    if meta.uid() != ctx.uid {
        return Some("自分の持ち物ではない".to_string());
    }
    if meta.file_type().is_dir() && ctx.mount_inside(&real.to_string_lossy()) {
        return Some("中にマウントがある".to_string());
    }
    if ctx.procs().in_use(&real) {
        return Some("使用中のファイルがある".to_string());
    }
    None
}

pub fn delete_paths<F>(
    ctx: &Context,
    items: &[Item],
    roots: &[PathBuf],
    age_limit: Option<f64>,
    recheck: Option<F>,
    unit: &str,
) -> Outcome
where
    F: Fn(&Context, &Item) -> Option<String>,
{
    let mut out = Outcome::with_unit(unit);
    let real_roots: Vec<PathBuf> = roots.iter().map(|r| realpath_best_effort(r)).collect();
    let fresh = if age_limit.is_some() {
        let paths: Vec<PathBuf> = items.iter().filter_map(|i| i.path.clone()).collect();
        du_measure(&paths)
    } else {
        HashMap::new()
    };

    for item in items {
        let Some(ref p) = item.path else {
            continue;
        };
        let roots_for: Vec<PathBuf> = if let Some(ref root) = item.extra.root {
            vec![root.clone()]
        } else {
            real_roots.clone()
        };
        let mut reason = safety_reason(ctx, p, &roots_for);
        if reason.is_none() {
            if let Some(limit) = age_limit {
                if let Some(&(_, mt)) = fresh.get(p) {
                    if mt >= limit {
                        reason = Some("直前に更新された".to_string());
                    }
                }
            }
        }
        if reason.is_none() {
            if let Some(ref f) = recheck {
                reason = f(ctx, item);
            }
        }
        if let Some(r) = reason {
            out.skipped.push(format!("{}: {r}", ctx.short(p)));
            continue;
        }
        let size = fresh.get(p).map(|&(s, _)| s).unwrap_or(item.size);
        match remove_tree(p, ctx.uid) {
            Ok(()) => {
                out.done += 1;
                out.freed = out.freed.saturating_add(size);
            }
            Err(e) => {
                out.errors.push(format!("{}: {e}", ctx.short(p)));
            }
        }
    }
    out
}

// ---- VDF parser (Steam libraryfolders.vdf) ---------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfNode {
    Map(BTreeMap<String, VdfNode>),
    Str(String),
}

impl VdfNode {
    pub fn as_map(&self) -> Option<&BTreeMap<String, VdfNode>> {
        match self {
            VdfNode::Map(m) => Some(m),
            VdfNode::Str(_) => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            VdfNode::Str(s) => Some(s.as_str()),
            VdfNode::Map(_) => None,
        }
    }
}

fn unescape_vdf(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push('\\');
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_vdf(text: &str) -> BTreeMap<String, VdfNode> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#""((?:[^"\\]|\\.)*)"|([{}])"#).expect("valid vdf regex"));

    let mut stack: Vec<(Option<String>, BTreeMap<String, VdfNode>)> = vec![(None, BTreeMap::new())];
    let mut key: Option<String> = None;

    for caps in re.captures_iter(text) {
        if let Some(brace) = caps.get(2) {
            if brace.as_str() == "{" {
                stack.push((key.take(), BTreeMap::new()));
            } else if stack.len() > 1 {
                let (k_opt, map) = stack.pop().expect("len > 1");
                if let Some(k) = k_opt {
                    stack
                        .last_mut()
                        .expect("parent exists")
                        .1
                        .insert(k, VdfNode::Map(map));
                }
                key = None;
            } else {
                key = None;
            }
        } else if let Some(str_m) = caps.get(1) {
            let s = unescape_vdf(str_m.as_str());
            if let Some(k) = key.take() {
                stack
                    .last_mut()
                    .expect("stack non-empty")
                    .1
                    .insert(k, VdfNode::Str(s));
            } else {
                key = Some(s);
            }
        }
    }
    while stack.len() > 1 {
        let (k_opt, map) = stack.pop().expect("len > 1");
        if let Some(k) = k_opt {
            stack
                .last_mut()
                .expect("parent exists")
                .1
                .insert(k, VdfNode::Map(map));
        }
    }
    stack.pop().map(|(_, m)| m).unwrap_or_default()
}

// ---- Individual Categories -------------------------------------------------

fn expand_home(home: &Path, raw: &str) -> PathBuf {
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn walk_toml_sources(home: &Path, val: &toml::Value, found: &mut HashSet<PathBuf>) {
    match val {
        toml::Value::Table(tbl) => {
            for (k, v) in tbl {
                if k == "source" {
                    if let toml::Value::String(s) = v {
                        found.insert(realpath_best_effort(&expand_home(home, s)));
                    }
                } else {
                    walk_toml_sources(home, v, found);
                }
            }
        }
        toml::Value::Array(arr) => {
            for v in arr {
                walk_toml_sources(home, v, found);
            }
        }
        _ => {}
    }
}

fn codex_staging_root(ctx: &Context) -> PathBuf {
    ctx.home.join(".codex/.tmp/bundled-marketplaces")
}

fn codex_active_sources(ctx: &Context) -> HashSet<PathBuf> {
    let mut found = HashSet::new();
    let Ok(text) = fs::read_to_string(ctx.home.join(".codex/config.toml")) else {
        return found;
    };
    let Ok(val) = toml::from_str::<toml::Value>(&text) else {
        return found;
    };
    walk_toml_sources(&ctx.home, &val, &mut found);
    found
}

fn collect_codex_staging(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("個");
    let root = codex_staging_root(ctx);
    let Ok(rd) = fs::read_dir(&root) else {
        return col;
    };
    let mut entries: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let s = name.to_str()?;
            if !s.contains(".staging-") {
                return None;
            }
            let meta = e.metadata().ok()?;
            meta.file_type().is_dir().then(|| e.path())
        })
        .collect();
    entries.sort();
    if entries.is_empty() {
        return col;
    }

    let (active, sizes) = rayon::join(|| codex_active_sources(ctx), || du_measure(&entries));
    let limit = ctx.now - DAY;
    for p in entries {
        let (size, mtime) = sizes.get(&p).copied().unwrap_or((0, 0.0));
        let label = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let item = Item::new(label, size, mtime, Some(p.clone()));
        if active.contains(&realpath_best_effort(&p)) {
            col.skip(item, "設定 (config.toml) で使用中");
        } else if mtime >= limit {
            col.skip(item, "24 時間以内に更新");
        } else if ctx.procs().in_use(&p) {
            col.skip(item, "使用中のファイルがある");
        } else {
            col.items.push(item);
        }
    }
    col
}

fn clean_codex_staging(ctx: &Context, col: &Collected) -> Outcome {
    let active = codex_active_sources(ctx);
    let roots = [codex_staging_root(ctx)];
    delete_paths(
        ctx,
        &col.items,
        &roots,
        Some(ctx.now - DAY),
        Some(|_c: &Context, i: &Item| {
            let p = i.path.as_ref()?;
            active
                .contains(&realpath_best_effort(p))
                .then(|| "設定 (config.toml) で使用中".to_string())
        }),
        "個",
    )
}

pub fn git_local_work(p: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(p).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    let mut stack = vec![(p.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if name == ".git" {
                let d_str = d.to_string_lossy();
                let st = run_cmd(
                    &["git", "--no-optional-locks", "-C", &d_str, "status", "--porcelain"],
                    Duration::from_secs(120),
                );
                let Some(st) = st else {
                    return Some("git の状態を確かめられない".to_string());
                };
                if !st.success() {
                    return Some("git の状態を確かめられない".to_string());
                }
                if !st.stdout.trim().is_empty() {
                    return Some("git に未コミットの変更がある".to_string());
                }
                let log = run_cmd(
                    &[
                        "git",
                        "--no-optional-locks",
                        "-C",
                        &d_str,
                        "log",
                        "--branches",
                        "--not",
                        "--remotes",
                        "--oneline",
                        "-n",
                        "1",
                    ],
                    Duration::from_secs(120),
                );
                let Some(log) = log else {
                    return Some("git に push していないコミットがある".to_string());
                };
                if !log.success() || !log.stdout.trim().is_empty() {
                    return Some("git に push していないコミットがある".to_string());
                }
            } else if depth < 3 && !WALK_PRUNE.contains(&name) {
                if let Ok(em) = entry.metadata() {
                    if em.file_type().is_dir() {
                        stack.push((entry.path(), depth + 1));
                    }
                }
            }
        }
    }
    None
}

fn stale_tmp_roots(ctx: &Context) -> [PathBuf; 2] {
    [ctx.var_tmp.clone(), ctx.home.join(".cache/codex")]
}

fn collect_stale_tmp(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("件");
    let roots = stale_tmp_roots(ctx);
    let mut cands = Vec::new();
    for root in &roots {
        let Ok(rd) = fs::read_dir(root) else {
            continue;
        };
        let mut root_entries = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("systemd-private-") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.uid() != ctx.uid {
                continue;
            }
            let ft = meta.file_type();
            if ft.is_dir() || ft.is_file() || ft.is_symlink() {
                root_entries.push(entry.path());
            }
        }
        root_entries.sort();
        cands.extend(root_entries);
    }

    let sizes = du_measure(&cands);
    let limit = ctx.now - ctx.min_age_days * DAY;

    let checked: Vec<(Item, Option<String>)> = cands
        .into_par_iter()
        .map(|p| {
            let (size, mtime) = sizes.get(&p).copied().unwrap_or((0, 0.0));
            let item = Item::new(ctx.short(&p), size, mtime, Some(p.clone()));
            let reason = if p.join(".git").is_file() {
                Some("git の worktree (git worktree remove で消す)".to_string())
            } else if mtime >= limit {
                Some(format!("{} 日以内に更新", format_g(ctx.min_age_days)))
            } else if ctx.procs().in_use(&p) {
                Some("使用中のファイルがある".to_string())
            } else {
                git_local_work(&p)
            };
            (item, reason)
        })
        .collect();

    for (item, reason) in checked {
        if let Some(r) = reason {
            col.skip(item, r);
        } else {
            col.items.push(item);
        }
    }
    col
}

fn clean_stale_tmp(ctx: &Context, col: &Collected) -> Outcome {
    let roots = stale_tmp_roots(ctx);
    delete_paths(
        ctx,
        &col.items,
        &roots,
        Some(ctx.now - ctx.min_age_days * DAY),
        Some(|_c: &Context, i: &Item| i.path.as_deref().and_then(git_local_work)),
        "件",
    )
}

const APP_CACHE_BASES: &[&str] = &[".config", ".cache", ".local/share", ".var/app"];

fn app_of(ctx: &Context, base: &str, p: &Path) -> (String, Vec<PathBuf>, Option<String>) {
    let rel = p
        .strip_prefix(ctx.home.join(base))
        .unwrap_or(p);
    let first = rel
        .components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .unwrap_or_default();
    if base == ".var/app" {
        let dir = ctx.home.join(".var/app").join(&first);
        (first.clone(), vec![dir], Some(first))
    } else {
        let dirs = [".config", ".cache", ".local/share"]
            .iter()
            .map(|b| ctx.home.join(b).join(&first))
            .collect();
        (first, dirs, None)
    }
}

fn app_running(ctx: &Context, item: &Item) -> bool {
    if let Some(ref fid) = item.extra.flatpak {
        if ctx.flatpak_running().contains(fid) {
            return true;
        }
    }
    item.extra
        .app_dirs
        .iter()
        .any(|d| d.is_dir() && (ctx.procs().in_use(d) || ctx.procs().mentions(d)))
}

pub fn collect_app_cache(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("件");
    let per_base: Vec<(&str, Vec<PathBuf>)> = APP_CACHE_BASES
        .par_iter()
        .map(|&base| {
            let paths = find_chromium_caches(
                &ctx.home.join(base),
                top_prune_for(base),
                base == ".var/app",
                6,
            );
            (base, paths)
        })
        .collect();

    let mut cands = Vec::new();
    for (base, paths) in per_base {
        for p in paths {
            let (app, dirs, fid) = app_of(ctx, base, &p);
            let mut item = Item::new(ctx.short(&p), 0, 0.0, Some(p));
            item.extra.app = Some(app);
            item.extra.app_dirs = dirs;
            item.extra.flatpak = fid;
            cands.push(item);
        }
    }

    let thumbs = ctx.home.join(".cache/thumbnails");
    if thumbs.is_dir() {
        let mut item = Item::new(ctx.short(&thumbs), 0, 0.0, Some(thumbs));
        item.extra.app = Some("サムネイル".to_string());
        cands.push(item);
    }

    let measure_paths: Vec<PathBuf> = cands.iter().filter_map(|i| i.path.clone()).collect();
    let sizes = du_measure(&measure_paths);

    for mut item in cands {
        if let Some(ref p) = item.path {
            let (sz, mt) = sizes.get(p).copied().unwrap_or((0, 0.0));
            item.size = sz;
            item.mtime = mt;
        }
        if app_running(ctx, &item) {
            col.skip(item, "起動中");
        } else if item
            .path
            .as_deref()
            .map(|p| ctx.procs().in_use(p))
            .unwrap_or(false)
        {
            col.skip(item, "使用中のファイルがある");
        } else {
            col.items.push(item);
        }
    }
    col
}

fn clean_app_cache(ctx: &Context, col: &Collected) -> Outcome {
    let roots: Vec<PathBuf> = APP_CACHE_BASES.iter().map(|b| ctx.home.join(b)).collect();
    delete_paths(
        ctx,
        &col.items,
        &roots,
        None,
        Some(|c: &Context, i: &Item| app_running(c, i).then(|| "起動した".to_string())),
        "件",
    )
}

fn steam_libraries(ctx: &Context) -> (Vec<PathBuf>, HashSet<String>, Vec<String>) {
    let mut seen_vdf = HashSet::new();
    let mut libs = Vec::new();
    let mut seen_lib = HashSet::new();
    let mut installed = HashSet::new();
    let mut missing = Vec::new();

    let candidates = [
        ctx.home.join(".local/share/Steam"),
        ctx.home.join(".steam/steam"),
        ctx.home
            .join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    for base in candidates {
        let vdf = base.join("steamapps/libraryfolders.vdf");
        if !vdf.is_file() {
            continue;
        }
        let real_vdf = realpath_best_effort(&vdf);
        if !seen_vdf.insert(real_vdf) {
            continue;
        }
        let Ok(bytes) = fs::read(&vdf) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let data = parse_vdf(&text);
        let folders = data
            .get("libraryfolders")
            .or_else(|| data.get("LibraryFolders"))
            .and_then(VdfNode::as_map);
        if let Some(folders_map) = folders {
            for v in folders_map.values() {
                let Some(entry) = v.as_map() else {
                    continue;
                };
                if let Some(apps) = entry.get("apps").and_then(VdfNode::as_map) {
                    for app_id in apps.keys() {
                        if !app_id.is_empty() && app_id.bytes().all(|b| b.is_ascii_digit()) {
                            installed.insert(app_id.clone());
                        }
                    }
                }
                let Some(path_str) = entry.get("path").and_then(VdfNode::as_str) else {
                    continue;
                };
                let real = realpath_best_effort(Path::new(path_str));
                if !seen_lib.insert(real.clone()) {
                    continue;
                }
                if real.join("steamapps").is_dir() {
                    libs.push(real);
                } else {
                    missing.push(path_str.to_string());
                }
            }
        }
    }

    static ACF_RE: OnceLock<Regex> = OnceLock::new();
    let acf_re =
        ACF_RE.get_or_init(|| Regex::new(r"^appmanifest_(\d+)\.acf$").expect("valid acf regex"));
    for lib in &libs {
        let Ok(rd) = fs::read_dir(lib.join("steamapps")) else {
            continue;
        };
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if let Some(caps) = acf_re.captures(name) {
                    installed.insert(caps[1].to_string());
                }
            }
        }
    }
    (libs, installed, missing)
}

fn steam_orphans(libs: &[PathBuf], installed: &HashSet<String>, sub: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for lib in libs {
        let Ok(rd) = fs::read_dir(lib.join("steamapps").join(sub)) else {
            continue;
        };
        for entry in rd.flatten() {
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(num) = name.parse::<u64>() else {
                continue;
            };
            if num == 0 || num >= (1_u64 << 31) || installed.contains(name) {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.file_type().is_dir() {
                    out.push(entry.path());
                }
            }
        }
    }
    out.sort();
    out
}

pub fn collect_steam_shaders(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("件");
    let (libs, installed, missing) = steam_libraries(ctx);
    if libs.is_empty() {
        return col;
    }
    let shaders = steam_orphans(&libs, &installed, "shadercache");
    let compat = steam_orphans(&libs, &installed, "compatdata");
    let mut both = Vec::with_capacity(shaders.len() + compat.len());
    both.extend(shaders.iter().cloned());
    both.extend(compat.iter().cloned());
    let sizes = du_measure(&both);
    let limit = ctx.now - DAY;

    for p in shaders {
        let (size, mtime) = sizes.get(&p).copied().unwrap_or((0, 0.0));
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let lib_disp = p
            .parent()
            .and_then(|x| x.parent())
            .and_then(|x| x.parent())
            .map(|x| x.display().to_string())
            .unwrap_or_default();
        let item = Item::new(format!("AppID {name} ({lib_disp})"), size, mtime, Some(p.clone()));
        if mtime >= limit {
            col.skip(item, "24 時間以内に更新");
        } else if ctx.procs().in_use(&p) {
            col.skip(item, "使用中のファイルがある");
        } else {
            col.items.push(item);
        }
    }

    if !compat.is_empty() {
        let total: u64 = compat
            .iter()
            .map(|p| sizes.get(p).map(|&(s, _)| s).unwrap_or(0))
            .sum();
        let mut ids: Vec<String> = compat
            .iter()
            .take(6)
            .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
            .collect();
        let suffix = if compat.len() > 6 { " …" } else { "" };
        let joined = ids.drain(..).collect::<Vec<_>>().join(", ");
        col.info.push(format!(
            "Steam: アンインストール済みゲームの Proton 環境 {} 件 {} (AppID {joined}{suffix})。セーブデータを含みうるので消さない",
            compat.len(),
            human(total),
        ));
    }

    if !missing.is_empty() {
        col.notes
            .push(format!("見つからない Steam ライブラリ: {}", missing.join(", ")));
    }
    col
}

fn clean_steam_shaders(ctx: &Context, col: &Collected) -> Outcome {
    let (libs, _, _) = steam_libraries(ctx);
    let roots: Vec<PathBuf> = libs
        .into_iter()
        .map(|l| l.join("steamapps/shadercache"))
        .collect();
    delete_paths::<fn(&Context, &Item) -> Option<String>>(
        ctx,
        &col.items,
        &roots,
        Some(ctx.now - DAY),
        None,
        "件",
    )
}

fn collect_nix_garbage(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("個");
    let (graph_opt, (roots_opt, keep_drv)) = rayon::join(
        || load_store_graph(&ctx.nix_db_path),
        || rayon::join(gc_roots, keep_derivations),
    );
    let (Some(graph), Some(roots)) = (graph_opt, roots_opt) else {
        col.error =
            Some("Nix のストア情報を読めない (nix path-info / nix-store --gc --print-roots)".to_string());
        return col;
    };
    let state = Arc::new(NixState::new(graph, roots, keep_drv));
    let _ = ctx.nix.set(Some(Arc::clone(&state)));
    let dead = state.dead(&[], &HashSet::new());
    col.items.push(Item::new("到達不能", dead.size, 0.0, None));
    col.count = Some(dead.count);
    col
}

fn clean_nix_garbage(out_stream: &mut dyn Write) -> Outcome {
    let mut out = Outcome::with_unit("個");
    let _ = writeln!(out_stream, "    nix-store --gc を実行中 (数分かかることがある)…");
    let _ = out_stream.flush();
    let Some(proc) = run_cmd(&["nix-store", "--gc"], Duration::from_secs(6 * 3600)) else {
        out.errors
            .push("nix-store --gc が失敗した: 実行できない".to_string());
        return out;
    };
    if !proc.success() {
        let tail = proc
            .stderr
            .trim()
            .lines()
            .last()
            .unwrap_or("?")
            .to_string();
        out.errors.push(format!("nix-store --gc が失敗した: {tail}"));
        return out;
    }
    let combined = format!("{}\n{}", proc.stdout, proc.stderr);
    let (done, freed) = parse_nix_gc(&combined);
    out.done = done;
    out.freed = freed;
    out.message = "nix-store の報告".to_string();
    out
}

pub fn collect_profile_gens(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("世代");
    let pdir = ctx.home.join(".local/state/nix/profiles");
    for (base, gens) in generation_links(&pdir) {
        let prof_path = pdir.join(&base);
        let cur = current_generation(&prof_path);
        let keep_start = gens.len().saturating_sub(ctx.keep_generations);
        let mut keep: HashSet<usize> = gens[keep_start..].iter().map(|(n, _)| *n).collect();
        if let Some(c) = cur {
            keep.insert(c);
        }
        for (n, link) in gens {
            if keep.contains(&n) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&link) else {
                continue;
            };
            let mtime = meta.mtime() as f64 + (meta.mtime_nsec() as f64) * 1e-9;
            let mut item = Item::new(format!("{base} {n}"), 0, mtime, Some(link));
            item.extra.profile = Some(prof_path.clone());
            col.items.push(item);
        }
    }
    col
}

fn clean_profile_gens(ctx: &Context, col: &Collected) -> Outcome {
    let mut out = Outcome::with_unit("世代");
    let profs: BTreeSet<PathBuf> = col
        .items
        .iter()
        .filter_map(|i| i.extra.profile.clone())
        .collect();
    let keep_arg = format!("+{}", ctx.keep_generations);
    for prof in profs {
        let prof_str = prof.to_string_lossy().into_owned();
        let proc = run_cmd(
            &[
                "nix-env",
                "--profile",
                &prof_str,
                "--delete-generations",
                &keep_arg,
            ],
            Duration::from_secs(1800),
        );
        let Some(proc) = proc else {
            out.errors
                .push(format!("{}: nix-env を実行できない", ctx.short(&prof)));
            continue;
        };
        if !proc.success() {
            out.errors
                .push(format!("{}: {}", ctx.short(&prof), proc.stderr.trim()));
            continue;
        }
        out.done += col
            .items
            .iter()
            .filter(|i| i.extra.profile.as_ref() == Some(&prof))
            .count();
    }
    out
}

pub fn docker_size(s: &str) -> u64 {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"([\d.]+)\s*([kKMGTP]?)B").expect("valid docker size regex"));
    let Some(caps) = re.captures(s) else {
        return 0;
    };
    let val: f64 = caps[1].parse().unwrap_or(0.0);
    let mult: f64 = match &caps[2] {
        "" => 1.0,
        "k" | "K" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        _ => 1.0,
    };
    (val * mult).round() as u64
}

fn json_lines(text: &str) -> Vec<serde_json::Map<String, Value>> {
    let mut out = Vec::new();
    for line in text.lines() {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(line) {
            out.push(map);
        }
    }
    out
}

fn json_str_or(map: &serde_json::Map<String, Value>, key: &str, default: &str) -> String {
    match map.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => default.to_string(),
    }
}

fn collect_docker() -> Collected {
    let mut col = Collected::with_unit("件");
    if which("docker").is_none() {
        col.error = Some("docker コマンドが無い".to_string());
        return col;
    }
    let info = run_cmd(
        &["docker", "info", "--format", "{{.ServerVersion}}"],
        Duration::from_secs(30),
    );
    if !info.as_ref().map(|p| p.success()).unwrap_or(false) {
        col.error = Some("Docker デーモンに接続できない".to_string());
        return col;
    }

    let (df, (verbose, dangling)) = rayon::join(
        || run_cmd(&["docker", "system", "df", "--format", "{{json .}}"], Duration::from_secs(300)),
        || {
            rayon::join(
                || {
                    run_cmd(
                        &["docker", "system", "df", "-v", "--format", "{{json .}}"],
                        Duration::from_secs(300),
                    )
                },
                || {
                    run_cmd(
                        &["docker", "images", "--filter", "dangling=true", "-q", "--no-trunc"],
                        Duration::from_secs(120),
                    )
                },
            )
        },
    );

    if let Some(df_out) = df {
        for d in json_lines(&df_out.stdout) {
            if d.get("Type").and_then(Value::as_str) == Some("Build Cache") {
                let rec = json_str_or(&d, "Reclaimable", "");
                let size = docker_size(&rec);
                if size > 0 {
                    let count = json_str_or(&d, "TotalCount", "?");
                    let total_sz = json_str_or(&d, "Size", "?");
                    col.items.push(Item::new(
                        format!("ビルドキャッシュ ({count} 件、全体 {total_sz})"),
                        size,
                        0.0,
                        None,
                    ));
                }
            }
        }
    }

    let mut images = Vec::new();
    if let Some(v_out) = verbose {
        for d in json_lines(&v_out.stdout) {
            if let Some(Value::Array(arr)) = d.get("Images") {
                for im in arr {
                    if let Value::Object(obj) = im {
                        images.push(obj.clone());
                    }
                }
            }
        }
    }

    let ids: HashSet<String> = dangling
        .map(|p| p.stdout.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();

    let dl: Vec<&serde_json::Map<String, Value>> = images
        .iter()
        .filter(|im| {
            im.get("ID")
                .and_then(Value::as_str)
                .map(|id| ids.contains(id))
                .unwrap_or(false)
        })
        .collect();
    if !dl.is_empty() {
        let sum_sz: u64 = dl
            .iter()
            .map(|im| docker_size(&json_str_or(im, "UniqueSize", "")))
            .sum();
        col.items.push(Item::new(
            format!("dangling イメージ {} 個 (他と共有しない層)", dl.len()),
            sum_sz,
            0.0,
            None,
        ));
    }

    let mut unused: Vec<(u64, &serde_json::Map<String, Value>)> = images
        .iter()
        .filter(|im| {
            let not_dangling = im
                .get("ID")
                .and_then(Value::as_str)
                .map(|id| !ids.contains(id))
                .unwrap_or(true);
            not_dangling && json_str_or(im, "Containers", "") == "0"
        })
        .map(|im| (docker_size(&json_str_or(im, "UniqueSize", "")), im))
        .collect();
    unused.sort_by(|a, b| b.0.cmp(&a.0));

    if !unused.is_empty() {
        let desc: Vec<String> = unused
            .into_iter()
            .map(|(_, im)| {
                let repo = json_str_or(im, "Repository", "None");
                let tag = json_str_or(im, "Tag", "None");
                let sz = json_str_or(im, "Size", "None");
                let uniq = json_str_or(im, "UniqueSize", "None");
                format!("{repo}:{tag} {sz} (固有 {uniq})")
            })
            .collect();
        col.info.push(format!(
            "Docker: コンテナーの無いタグ付きイメージ — {}。docker run で都度使うものもあるので、不要と確かめてから docker rmi <名前>。固有の分だけ空く",
            desc.join("、")
        ));
    }

    col
}

fn clean_docker() -> Outcome {
    static BUILDER_RE: OnceLock<Regex> = OnceLock::new();
    static IMAGE_RE: OnceLock<Regex> = OnceLock::new();
    let builder_re = BUILDER_RE.get_or_init(|| Regex::new(r"Total:\s*(\S+)").expect("valid regex"));
    let image_re = IMAGE_RE
        .get_or_init(|| Regex::new(r"Total reclaimed space:\s*(\S+)").expect("valid regex"));

    let mut out = Outcome::with_unit("回");
    let cmds: [(&[&str], &Regex); 2] = [
        (&["docker", "builder", "prune", "-a", "-f"], builder_re),
        (&["docker", "image", "prune", "-f"], image_re),
    ];
    for (cmd, re) in cmds {
        let Some(proc) = run_cmd(cmd, Duration::from_secs(3 * 3600)) else {
            out.errors.push(format!("{} が失敗した", cmd.join(" ")));
            continue;
        };
        if !proc.success() {
            out.errors.push(format!("{} が失敗した", cmd.join(" ")));
            continue;
        }
        out.done += 1;
        if let Some(caps) = re.captures(&proc.stdout) {
            out.freed = out.freed.saturating_add(docker_size(&caps[1]));
        }
    }
    out.message = "docker の報告".to_string();
    out
}

const DEV_CACHE_PATHS: &[&str] = &[
    ".cache/go-build",
    ".cargo/registry/cache",
    ".cargo/registry/src",
    ".cargo/git/checkouts",
    ".npm/_cacache",
    ".gradle/caches",
    ".cache/pip",
    ".cache/uv",
    ".cache/yarn",
    ".cache/pnpm",
    ".local/share/pnpm/store",
    ".bun/install/cache",
];

fn uv_symlink_mode(ctx: &Context) -> bool {
    if env::var("UV_LINK_MODE").ok().as_deref() == Some("symlink") {
        return true;
    }
    let Ok(text) = fs::read_to_string(ctx.home.join(".config/uv/uv.toml")) else {
        return false;
    };
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?m)^\s*link-mode\s*=\s*"symlink""#).expect("valid uv regex"));
    re.is_match(&text)
}

fn dev_cache_busy(ctx: &Context, item: &Item) -> Option<String> {
    let rel = item.extra.rel.as_deref()?;
    if rel.starts_with(".gradle/")
        && ctx
            .procs()
            .mentions(Path::new("org.gradle.launcher.daemon"))
    {
        return Some("Gradle デーモンが動いている".to_string());
    }
    if rel == ".cache/uv" && uv_symlink_mode(ctx) {
        return Some("uv が symlink 方式 (仮想環境が壊れる)".to_string());
    }
    None
}

fn collect_dev_cache(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("件");
    let mut cands = Vec::new();
    for &rel in DEV_CACHE_PATHS {
        let p = ctx.home.join(rel);
        if p.is_dir() {
            let parent_real = p
                .parent()
                .map(realpath_best_effort)
                .unwrap_or_else(|| ctx.home.clone());
            let mut item = Item::new(format!("~/{rel}"), 0, 0.0, Some(p));
            item.extra.rel = Some(rel.to_string());
            item.extra.root = Some(parent_real);
            cands.push(item);
        }
    }
    let paths: Vec<PathBuf> = cands.iter().filter_map(|i| i.path.clone()).collect();
    let sizes = du_measure(&paths);
    for mut item in cands {
        if let Some(ref p) = item.path {
            let (sz, mt) = sizes.get(p).copied().unwrap_or((0, 0.0));
            item.size = sz;
            item.mtime = mt;
        }
        if let Some(reason) = dev_cache_busy(ctx, &item) {
            col.skip(item, reason);
        } else if item
            .path
            .as_deref()
            .map(|p| ctx.procs().in_use(p))
            .unwrap_or(false)
        {
            col.skip(item, "使用中のファイルがある");
        } else if item.size > 0 {
            col.items.push(item);
        }
    }
    col
}

fn clean_dev_cache(ctx: &Context, col: &Collected) -> Outcome {
    let roots = [ctx.home.clone()];
    delete_paths(ctx, &col.items, &roots, None, Some(dev_cache_busy), "件")
}

const LOCAL_FS: &[&str] = &[
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "vfat", "exfat", "ntfs", "ntfs3", "fuseblk",
    "zfs", "bcachefs",
];

fn trash_dirs(ctx: &Context) -> Vec<PathBuf> {
    let mut dirs = vec![ctx.home.join(".local/share/Trash")];
    for (mp, fstype) in ctx.mounts() {
        if LOCAL_FS.contains(&fstype.as_str()) && mp != "/" {
            let m = Path::new(mp);
            dirs.push(m.join(format!(".Trash-{}", ctx.uid)));
            dirs.push(m.join(".Trash").join(ctx.uid.to_string()));
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for d in dirs {
        let real = realpath_best_effort(&d);
        if seen.insert(real.clone()) && real.join("files").is_dir() {
            out.push(real);
        }
    }
    out
}

fn collect_trash(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("件");
    let mut cands = Vec::new();
    for d in trash_dirs(ctx) {
        for sub in ["files", "expunged"] {
            let Ok(rd) = fs::read_dir(d.join(sub)) else {
                continue;
            };
            for entry in rd.flatten() {
                cands.push(entry.path());
            }
        }
    }
    cands.sort();
    let sizes = du_measure(&cands);
    for p in cands {
        let (size, mtime) = sizes.get(&p).copied().unwrap_or((0, 0.0));
        let item = Item::new(ctx.short(&p), size, mtime, Some(p.clone()));
        if ctx.procs().in_use(&p) {
            col.skip(item, "使用中のファイルがある");
        } else {
            col.items.push(item);
        }
    }
    col
}

fn clean_trash(ctx: &Context, col: &Collected) -> Outcome {
    let roots: Vec<PathBuf> = trash_dirs(ctx)
        .into_iter()
        .flat_map(|d| [d.join("files"), d.join("expunged")])
        .collect();
    let out = delete_paths::<fn(&Context, &Item) -> Option<String>>(
        ctx, &col.items, &roots, None, None, "件",
    );
    for item in &col.items {
        let Some(ref p) = item.path else {
            continue;
        };
        if !p.exists() {
            if let (Some(base), Some(name)) = (p.parent().and_then(|x| x.parent()), p.file_name()) {
                let mut info_name = name.to_os_string();
                info_name.push(".trashinfo");
                let info = base.join("info").join(info_name);
                if info.is_file() {
                    let _ = fs::remove_file(info);
                }
            }
        }
    }
    out
}

fn collect_logs(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("件");
    let limit = ctx.now - ctx.min_age_days * DAY;
    let ((c_count, c_bytes, c_mt), (n_count, n_bytes, n_mt)) = rayon::join(
        || old_files_summary(&ctx.coredump_dir, limit, 1),
        || old_files_summary(&ctx.nix_log_dir, limit, 2),
    );
    let specs = [
        (&ctx.coredump_dir, "コアダンプ", c_count, c_bytes, c_mt),
        (&ctx.nix_log_dir, "Nix のビルドログ", n_count, n_bytes, n_mt),
    ];
    let mut total_count = 0usize;
    for (root, label, count, bytes, max_mt) in specs {
        if count > 0 {
            let mut item = Item::new(
                format!("{label} {} 個 ({})", format_commas(count), root.display()),
                bytes,
                max_mt,
                Some(root.clone()),
            );
            item.extra.files = Some(count);
            col.items.push(item);
            total_count += count;
        }
    }
    col.count = Some(total_count);
    col
}

fn clean_logs(ctx: &Context, col: &Collected) -> Outcome {
    let mut out = Outcome::with_unit("個");
    let minutes = format!("+{}", (ctx.min_age_days * 1440.0) as i64);
    for item in &col.items {
        let Some(ref path) = item.path else {
            continue;
        };
        let root_str = path.to_string_lossy().into_owned();
        let proc = run_sudo(
            &["find", &root_str, "-xdev", "-type", "f", "-mmin", &minutes, "-delete"],
            Duration::from_secs(3600),
        );
        let Some(proc) = proc else {
            out.errors
                .push(format!("{root_str}: sudo を実行できない"));
            continue;
        };
        if !proc.success() {
            out.errors
                .push(format!("{root_str}: {}", proc.stderr.trim()));
            continue;
        }
        if *path == ctx.nix_log_dir {
            let _ = run_sudo(
                &[
                    "find",
                    &root_str,
                    "-xdev",
                    "-mindepth",
                    "1",
                    "-type",
                    "d",
                    "-empty",
                    "-delete",
                ],
                Duration::from_secs(600),
            );
        }
        out.done += item.extra.files.unwrap_or(0);
        out.freed = out.freed.saturating_add(item.size);
    }
    out
}

fn system_gens_policy() -> (bool, Option<usize>, Option<usize>) {
    static PATH_RE: OnceLock<Regex> = OnceLock::new();
    static KEEP_RE: OnceLock<Regex> = OnceLock::new();
    static OLDER_RE: OnceLock<Regex> = OnceLock::new();
    let path_re = PATH_RE.get_or_init(|| Regex::new(r"path=(\S+)").expect("valid path regex"));
    let keep_re = KEEP_RE
        .get_or_init(|| Regex::new(r"--delete-generations \+(\d+)").expect("valid keep regex"));
    let older_re =
        OLDER_RE.get_or_init(|| Regex::new(r"--delete-older-than (\d+)d").expect("valid older regex"));

    let proc = run_cmd(
        &[
            "systemctl",
            "show",
            "nix-gc.service",
            "-p",
            "LoadState",
            "-p",
            "ExecStartPre",
            "-p",
            "ExecStart",
        ],
        Duration::from_secs(30),
    );
    let mut text = proc.map(|p| p.stdout).unwrap_or_default();
    if !text.contains("LoadState=loaded") {
        return (false, None, None);
    }
    let scripts: HashSet<String> = path_re
        .captures_iter(&text)
        .map(|c| c[1].to_string())
        .collect();
    for script in scripts {
        if let Ok(meta) = fs::metadata(&script) {
            if meta.len() < 65536 {
                if let Ok(bytes) = fs::read(&script) {
                    text.push('\n');
                    text.push_str(&String::from_utf8_lossy(&bytes));
                }
            }
        }
    }
    let keep = keep_re.captures(&text).and_then(|c| c[1].parse().ok());
    let older = older_re.captures(&text).and_then(|c| c[1].parse().ok());
    (true, keep, older)
}

fn collect_system_gens(ctx: &Context) -> Collected {
    let mut col = Collected::with_unit("世代");
    let (loaded, keep, older) = system_gens_policy();
    if !loaded {
        col.error = Some("nix-gc.service が無い".to_string());
        return col;
    }
    let all_gens = generation_links(&ctx.system_profiles);
    let gens = all_gens.get("system").map(Vec::as_slice).unwrap_or(&[]);
    let cur = current_generation(&ctx.system_profiles.join("system"));
    let newest: HashSet<usize> = match keep {
        Some(k) if k > 0 => {
            let start = gens.len().saturating_sub(k);
            gens[start..].iter().map(|(n, _)| *n).collect()
        }
        _ => HashSet::new(),
    };

    for (n, link) in gens {
        let Ok(meta) = fs::symlink_metadata(link) else {
            continue;
        };
        let mtime = meta.mtime() as f64 + (meta.mtime_nsec() as f64) * 1e-9;
        if Some(*n) == cur {
            continue;
        }
        let by_keep = keep.is_some() && !newest.contains(n);
        let by_older = keep.is_none()
            && older
                .map(|d| mtime < ctx.now - (d as f64) * DAY)
                .unwrap_or(false);
        if by_keep || by_older {
            col.items
                .push(Item::new(format!("system {n}"), 0, mtime, Some(link.clone())));
        }
    }

    let mut policy = Vec::new();
    if let Some(k) = keep {
        policy.push(format!("直近 {k} 世代を残す"));
    }
    if let Some(o) = older {
        policy.push(format!("{o} 日より古い世代を消す"));
    }
    if !policy.is_empty() {
        col.notes
            .push(format!("nix-gc の方針: {}", policy.join("、")));
    }
    col
}

fn clean_system_gens(col: &Collected, out_stream: &mut dyn Write) -> Outcome {
    let mut out = Outcome::with_unit("世代");
    let _ = writeln!(
        out_stream,
        "    sudo systemctl start nix-gc.service を実行中 (数分かかることがある)…"
    );
    let _ = out_stream.flush();
    let proc = run_sudo(
        &["systemctl", "start", "nix-gc.service"],
        Duration::from_secs(6 * 3600),
    );
    let Some(proc) = proc else {
        out.errors
            .push("nix-gc.service が失敗した: sudo を実行できない".to_string());
        return out;
    };
    if !proc.success() {
        out.errors
            .push(format!("nix-gc.service が失敗した: {}", proc.stderr.trim()));
        return out;
    }
    out.done = col.items.len();
    out.message = "journalctl -u nix-gc に詳細".to_string();
    out
}

// ---- Category Dispatch & Orchestration -------------------------------------

pub fn has_work(id: &str, col: &Collected) -> bool {
    match id {
        "nix-garbage" => col.error.is_none() && (col.n() > 0 || col.share > 0),
        "docker" => col.error.is_none() && col.items.iter().any(|i| i.size > 0),
        "system-gens" => col.error.is_none(),
        _ => !col.items.is_empty(),
    }
}

pub fn removed_prefixes(cat: &CategoryMeta, col: &Collected) -> Vec<String> {
    if !cat.removes_paths {
        return Vec::new();
    }
    col.items
        .iter()
        .filter_map(|i| i.path.as_deref())
        .map(|p| realpath_best_effort(p).to_string_lossy().into_owned())
        .collect()
}

pub fn removed_links(id: &str, col: &Collected) -> HashSet<String> {
    if id != "profile-gens" && id != "system-gens" {
        return HashSet::new();
    }
    col.items
        .iter()
        .filter_map(|i| i.path.as_deref())
        .map(link_key)
        .collect()
}

pub fn collect_category(ctx: &Context, id: &str) -> Collected {
    match id {
        "codex-staging" => collect_codex_staging(ctx),
        "stale-tmp" => collect_stale_tmp(ctx),
        "app-cache" => collect_app_cache(ctx),
        "steam-shaders" => collect_steam_shaders(ctx),
        "nix-garbage" => collect_nix_garbage(ctx),
        "profile-gens" => collect_profile_gens(ctx),
        "docker" => collect_docker(),
        "dev-cache" => collect_dev_cache(ctx),
        "trash" => collect_trash(ctx),
        "logs" => collect_logs(ctx),
        "system-gens" => collect_system_gens(ctx),
        other => {
            let mut col = Collected::with_unit("件");
            col.error = Some(format!("未知の対象: {other}"));
            col
        }
    }
}

pub fn clean_category(
    ctx: &Context,
    id: &str,
    col: &Collected,
    out_stream: &mut dyn Write,
) -> Outcome {
    match id {
        "codex-staging" => clean_codex_staging(ctx, col),
        "stale-tmp" => clean_stale_tmp(ctx, col),
        "app-cache" => clean_app_cache(ctx, col),
        "steam-shaders" => clean_steam_shaders(ctx, col),
        "nix-garbage" => clean_nix_garbage(out_stream),
        "profile-gens" => clean_profile_gens(ctx, col),
        "docker" => clean_docker(),
        "dev-cache" => clean_dev_cache(ctx, col),
        "trash" => clean_trash(ctx, col),
        "logs" => clean_logs(ctx, col),
        "system-gens" => clean_system_gens(col, out_stream),
        other => Outcome {
            errors: vec![format!("未知の対象: {other}")],
            ..Outcome::with_unit("件")
        },
    }
}

pub fn collect_all(
    ctx: &Context,
    cats: &[&'static CategoryMeta],
    err: &mut dyn Write,
) -> HashMap<&'static str, Collected> {
    let need_flatpak = cats.iter().any(|c| c.id == "app-cache");
    ctx.warm_caches(need_flatpak);

    if ctx.progress {
        for cat in cats {
            ctx.say(&format!("{}: {}", cat.id, cat.title), err);
        }
    }

    let pairs: Vec<(&'static str, Collected)> = cats
        .par_iter()
        .map(|cat| (cat.id, collect_category(ctx, cat.id)))
        .collect();
    pairs.into_iter().collect()
}

pub fn attribute_store(
    ctx: &Context,
    results: &mut HashMap<&'static str, Collected>,
    path_cat_ids: &[&str],
    gen_cat_ids: &[&str],
    cumulative: bool,
) {
    let Some(nix) = ctx.nix_state() else {
        return;
    };
    if !results.contains_key("nix-garbage") {
        return;
    }

    let base = nix.dead(&[], &HashSet::new());
    let mut prefixes = Vec::new();
    for &cid in path_cat_ids {
        if let (Some(cat), Some(col)) = (find_category(cid), results.get(cid)) {
            prefixes.extend(removed_prefixes(cat, col));
        }
    }
    let after = if !prefixes.is_empty() && nix.removes_any(&prefixes, &HashSet::new()) {
        nix.dead(&prefixes, &HashSet::new())
    } else {
        base
    };
    if let Some(ng) = results.get_mut("nix-garbage") {
        ng.share = after.size.saturating_sub(base.size);
    }

    let mut links: HashSet<String> = HashSet::new();
    let mut prev = after;
    for &cid in gen_cat_ids {
        let Some(col) = results.get(cid) else {
            continue;
        };
        if col.error.is_some() {
            continue;
        }
        let mine = removed_links(cid, col);
        let cur: HashSet<String> = if cumulative {
            links.union(&mine).cloned().collect()
        } else {
            mine.clone()
        };
        let dead = if !mine.is_empty() && nix.removes_any(&[], &mine) {
            nix.dead(&prefixes, &cur)
        } else {
            prev
        };
        if let Some(col_mut) = results.get_mut(cid) {
            col_mut.share = dead.size.saturating_sub(prev.size);
        }
        if cumulative {
            links = cur;
            prev = dead;
        }
    }
}

pub fn local_state_info(ctx: &Context) -> Vec<String> {
    let root = ctx.home.join(".local/state");
    let dirs = collect_depth2_same_dev_dirs(&root);
    if dirs.is_empty() {
        return Vec::new();
    }
    let sizes = du_measure(&dirs);
    let age_limit = ctx.now - ctx.min_age_days * DAY;
    let mut rows: Vec<(u64, String)> = Vec::new();
    for p in dirs {
        let Some(&(size, mtime)) = sizes.get(&p) else {
            continue;
        };
        if size >= 256 * MIB && mtime < age_limit {
            if let Ok(rel) = p.strip_prefix(&root) {
                rows.push((
                    size,
                    format!(
                        "{} {} ({})",
                        rel.display(),
                        human(size),
                        age_text(ctx.now, mtime)
                    ),
                ));
            }
        }
    }
    if rows.is_empty() {
        return Vec::new();
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let more = if rows.len() > 6 { " ほか" } else { "" };
    let joined: Vec<String> = rows.into_iter().take(6).map(|(_, t)| t).collect();
    vec![format!(
        "~/.local/state の大きな作業ディレクトリ (作業の残骸か確かめてから手で消す) — {}{more}",
        joined.join("、")
    )]
}

pub fn journal_info() -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"take up ([\d.]+\s*[KMGT]?)").expect("valid journal regex"));
    let Some(proc) = run_cmd(&["journalctl", "--disk-usage"], Duration::from_secs(30)) else {
        return Vec::new();
    };
    if let Some(caps) = re.captures(&proc.stdout) {
        vec![format!(
            "journal {} (journald が上限つきで管理するので触れない)",
            &caps[1]
        )]
    } else {
        Vec::new()
    }
}
