use crate::util::{run_cmd, MIB, STORE};
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn norm_store(p: &str) -> String {
    if p.starts_with('/') {
        p.to_string()
    } else {
        format!("{STORE}/{p}")
    }
}

#[derive(Debug, Clone)]
pub struct StoreGraph {
    pub index: HashMap<String, usize>,
    pub sizes: Vec<u64>,
    pub refs: Vec<Vec<u32>>,
    pub derivers: Vec<i32>,
    pub is_drv: Vec<bool>,
    pub total: u64,
}

impl StoreGraph {
    pub fn from_parts(
        keys: Vec<String>,
        sizes: Vec<u64>,
        refs: Vec<Vec<usize>>,
        derivers: Vec<isize>,
    ) -> Self {
        let mut index = HashMap::with_capacity(keys.len());
        let mut is_drv = Vec::with_capacity(keys.len());
        for (i, k) in keys.into_iter().enumerate() {
            is_drv.push(k.ends_with(".drv"));
            index.insert(k, i);
        }
        let total = sizes.iter().copied().sum();
        let refs_u32 = refs
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                row.into_iter()
                    .filter(|&j| j != i)
                    .map(|j| j as u32)
                    .collect()
            })
            .collect();
        let derivers_i32 = derivers.into_iter().map(|d| d as i32).collect();
        Self {
            index,
            sizes,
            refs: refs_u32,
            derivers: derivers_i32,
            is_drv,
            total,
        }
    }
}

pub fn load_store_graph_sqlite(db_path: &Path) -> Option<StoreGraph> {
    if !db_path.is_file() {
        return None;
    }
    let path_str = db_path.to_str()?;
    let escaped = path_str.replace('%', "%25").replace('?', "%3F").replace('#', "%23");
    let uri = format!("file:{escaped}?mode=ro");
    let flags =
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&uri, flags).ok()?;
    let _ = conn.busy_timeout(Duration::from_secs(5));

    let mut id_to_idx: HashMap<i64, usize> = HashMap::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut sizes: Vec<u64> = Vec::new();
    let mut raw_derivers: Vec<Option<String>> = Vec::new();
    let mut is_drv: Vec<bool> = Vec::new();
    let mut total: u64 = 0;

    {
        let mut stmt = conn
            .prepare("SELECT id, path, deriver, COALESCE(narSize, 0) FROM ValidPaths")
            .ok()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .ok()?;

        for r in rows {
            let (id, path, deriver, nar_size) = r.ok()?;
            let key = norm_store(&path);
            let idx = sizes.len();
            let sz = nar_size.max(0) as u64;
            id_to_idx.insert(id, idx);
            is_drv.push(key.ends_with(".drv"));
            index.insert(key, idx);
            sizes.push(sz);
            total = total.saturating_add(sz);
            raw_derivers.push(deriver.filter(|d| !d.is_empty()));
        }
    }

    let n = sizes.len();
    let mut derivers = vec![-1_i32; n];
    for (i, d_opt) in raw_derivers.into_iter().enumerate() {
        if let Some(d) = d_opt {
            if let Some(&di) = index.get(&norm_store(&d)) {
                derivers[i] = di as i32;
            }
        }
    }

    let mut refs: Vec<Vec<u32>> = vec![Vec::new(); n];
    {
        let mut stmt = conn.prepare("SELECT referrer, reference FROM Refs").ok()?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .ok()?;
        for r in rows {
            let (from_id, to_id) = r.ok()?;
            if let (Some(&i), Some(&j)) = (id_to_idx.get(&from_id), id_to_idx.get(&to_id)) {
                if i != j {
                    refs[i].push(j as u32);
                }
            }
        }
    }

    Some(StoreGraph {
        index,
        sizes,
        refs,
        derivers,
        is_drv,
        total,
    })
}

pub fn load_store_graph_json() -> Option<StoreGraph> {
    let proc = run_cmd(&["nix", "path-info", "--all", "--json"], Duration::from_secs(900))?;
    if !proc.success() {
        return None;
    }
    let val: Value = serde_json::from_str(&proc.stdout).ok()?;
    let entries: Vec<(String, &Value)> = match &val {
        Value::Object(map) => map.iter().map(|(k, v)| (norm_store(k), v)).collect(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| {
                let path = v.get("path")?.as_str()?;
                Some((norm_store(path), v))
            })
            .collect(),
        _ => return None,
    };

    let n = entries.len();
    let mut index = HashMap::with_capacity(n);
    let mut sizes = vec![0_u64; n];
    let mut is_drv = Vec::with_capacity(n);
    let mut total = 0_u64;

    for (i, (key, v)) in entries.iter().enumerate() {
        is_drv.push(key.ends_with(".drv"));
        index.insert(key.clone(), i);
        let sz = v.get("narSize").and_then(Value::as_u64).unwrap_or(0);
        sizes[i] = sz;
        total = total.saturating_add(sz);
    }

    let mut refs = vec![Vec::new(); n];
    let mut derivers = vec![-1_i32; n];

    for (i, (_, v)) in entries.iter().enumerate() {
        if let Some(arr) = v.get("references").and_then(Value::as_array) {
            for r in arr {
                if let Some(rs) = r.as_str() {
                    if let Some(&j) = index.get(&norm_store(rs)) {
                        if j != i {
                            refs[i].push(j as u32);
                        }
                    }
                }
            }
        }
        if let Some(ds) = v.get("deriver").and_then(Value::as_str) {
            if !ds.is_empty() {
                if let Some(&di) = index.get(&norm_store(ds)) {
                    derivers[i] = di as i32;
                }
            }
        }
    }

    Some(StoreGraph {
        index,
        sizes,
        refs,
        derivers,
        is_drv,
        total,
    })
}

pub fn load_store_graph(nix_db_path: &Path) -> Option<StoreGraph> {
    load_store_graph_sqlite(nix_db_path).or_else(load_store_graph_json)
}

pub fn gc_roots() -> Option<Vec<(String, String)>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"^(?:"(.*)"|(.*?)) -> (/nix/store/[^/\s]+)"#).expect("valid gc roots regex")
    });

    let proc = run_cmd(&["nix-store", "--gc", "--print-roots"], Duration::from_secs(600))?;
    if !proc.success() {
        return None;
    }
    let mut roots = Vec::new();
    for line in proc.stdout.lines() {
        if let Some(caps) = re.captures(line) {
            let link = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            let target = caps[3].to_string();
            roots.push((link, target));
        }
    }
    Some(roots)
}

pub fn keep_derivations() -> bool {
    let Some(proc) = run_cmd(
        &["nix", "config", "show", "keep-derivations"],
        Duration::from_secs(30),
    ) else {
        return true;
    };
    if !proc.success() {
        return true;
    }
    proc.stdout.trim() != "false"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadSet {
    pub count: usize,
    pub size: u64,
}

#[derive(Debug)]
pub struct NixState {
    pub g: StoreGraph,
    pub roots: Vec<(String, String)>,
    pub keep_drv: bool,
    cache: Mutex<HashMap<(Vec<String>, Vec<String>), DeadSet>>,
}

impl NixState {
    pub fn new(graph: StoreGraph, roots: Vec<(String, String)>, keep_drv: bool) -> Self {
        Self {
            g: graph,
            roots,
            keep_drv,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn removes_any(&self, prefixes: &[String], links: &HashSet<String>) -> bool {
        let exact: HashSet<&str> = prefixes.iter().map(String::as_str).collect();
        let pre: Vec<String> = prefixes.iter().map(|p| format!("{p}/")).collect();
        self.roots.iter().any(|(link, _)| {
            links.contains(link)
                || exact.contains(link.as_str())
                || pre.iter().any(|p| link.starts_with(p))
        })
    }

    pub fn dead(&self, prefixes: &[String], links: &HashSet<String>) -> DeadSet {
        let mut key_pre = prefixes.to_vec();
        key_pre.sort();
        let mut key_links: Vec<String> = links.iter().cloned().collect();
        key_links.sort();
        let cache_key = (key_pre, key_links);

        if let Ok(guard) = self.cache.lock() {
            if let Some(&cached) = guard.get(&cache_key) {
                return cached;
            }
        }

        let exact: HashSet<&str> = prefixes.iter().map(String::as_str).collect();
        let pre: Vec<String> = prefixes.iter().map(|p| format!("{p}/")).collect();
        let g = &self.g;
        let n = g.sizes.len();
        let mut live = vec![false; n];
        let mut stack = Vec::with_capacity(self.roots.len());

        for (link, target) in &self.roots {
            if links.contains(link)
                || exact.contains(link.as_str())
                || pre.iter().any(|p| link.starts_with(p))
            {
                continue;
            }
            if let Some(&i) = g.index.get(target) {
                stack.push(i);
            }
        }

        while let Some(i) = stack.pop() {
            if live[i] {
                continue;
            }
            live[i] = true;
            for &r in &g.refs[i] {
                let ru = r as usize;
                if !live[ru] {
                    stack.push(ru);
                }
            }
            let d = g.derivers[i];
            if self.keep_drv && d >= 0 && !g.is_drv[i] {
                let du = d as usize;
                if !live[du] {
                    stack.push(du);
                }
            }
        }

        let mut live_count = 0usize;
        let mut live_size = 0_u64;
        for (sz, &is_live) in g.sizes.iter().zip(live.iter()) {
            if is_live {
                live_count += 1;
                live_size = live_size.saturating_add(*sz);
            }
        }

        let result = DeadSet {
            count: n - live_count,
            size: g.total.saturating_sub(live_size),
        };
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(cache_key, result);
        }
        result
    }
}

pub fn parse_nix_gc(text: &str) -> (usize, u64) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(\d+) store paths deleted, ([\d.]+) (\w+) freed")
            .expect("valid nix-gc regex")
    });
    let Some(caps) = re.captures(text) else {
        return (0, 0);
    };
    let count: usize = caps[1].parse().unwrap_or(0);
    let val: f64 = caps[2].parse().unwrap_or(0.0);
    let mult: f64 = match &caps[3] {
        "bytes" | "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => MIB as f64,
        "GiB" => (1024 * MIB) as f64,
        "TiB" => (1024_u64 * 1024 * MIB) as f64,
        _ => 1.0,
    };
    (count, (val * mult) as u64)
}

pub fn current_generation(profile: &Path) -> Option<usize> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r".*?-(\d+)-link$").expect("valid gen link regex"));

    let target = fs::read_link(profile).ok()?;
    let base = target.file_name()?.to_str()?;
    let caps = re.captures(base)?;
    caps[1].parse().ok()
}

pub fn generation_links(pdir: &Path) -> BTreeMap<String, Vec<(usize, PathBuf)>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(.+)-(\d+)-link$").expect("valid gen family regex"));

    let mut fam: BTreeMap<String, Vec<(usize, PathBuf)>> = BTreeMap::new();
    let Ok(rd) = fs::read_dir(pdir) else {
        return fam;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_symlink() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if let Some(caps) = re.captures(name) {
            if let Ok(num) = caps[2].parse::<usize>() {
                fam.entry(caps[1].to_string())
                    .or_default()
                    .push((num, entry.path()));
            }
        }
    }
    for gens in fam.values_mut() {
        gens.sort_by_key(|(n, _)| *n);
    }
    fam
}
