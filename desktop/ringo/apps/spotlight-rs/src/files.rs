//! Native local file search provider for Nix-Spotlight (replaces
//! `org.gnome.Nautilus.search-provider.ini`).
//!
//! Runs safely on a background worker thread using only `std` and `gio`.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gio::prelude::*;

use crate::providers::{category_label, Payload, Result};

const MAX_DEPTH: usize = 5;
const MAX_VISITED: usize = 20_000;
const MAX_DURATION: Duration = Duration::from_millis(160);

const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    ".cache",
    ".local",
    "__pycache__",
    ".venv",
    "venv",
    "dist",
    "build",
    "nix",
];

#[derive(Clone)]
struct ScoredHit {
    score: i32,
    depth: usize,
    name: String,
    path: PathBuf,
    is_dir: bool,
}

fn search_roots() -> (Vec<PathBuf>, Option<PathBuf>) {
    if let Ok(override_root) = std::env::var("SPOTLIGHT_FILE_SEARCH_ROOT") {
        let trimmed = override_root.trim();
        if !trimmed.is_empty() {
            let root = PathBuf::from(trimmed);
            if root.is_dir() {
                return (vec![root.clone()], Some(root));
            }
            return (Vec::new(), None);
        }
    }

    let home = std::env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut roots = Vec::new();
    if let Some(ref h) = home {
        for sub in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Videos",
        ] {
            let p = h.join(sub);
            if p.is_dir() {
                roots.push(p);
            }
        }
        if h.is_dir() {
            roots.push(h.clone());
        }
    }
    let gdrive = PathBuf::from("/mnt/googledrive");
    if gdrive.is_dir() {
        roots.push(gdrive);
    }
    (roots, home)
}

fn should_skip_dir(name: &str, include_hidden: bool) -> bool {
    if SKIP_DIRS.contains(&name) {
        return true;
    }
    if !include_hidden && name.starts_with('.') {
        return true;
    }
    false
}

fn match_score(name: &str, rel_path: &str, query_lower: &str, terms_lower: &[String]) -> Option<i32> {
    let name_lower = name.to_lowercase();
    if name_lower.is_empty() {
        return None;
    }
    if name_lower == query_lower {
        return Some(0);
    }
    if name_lower.starts_with(query_lower) {
        return Some(1);
    }
    if name_lower
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.'))
        .any(|w| !w.is_empty() && w.starts_with(query_lower))
    {
        return Some(2);
    }
    if name_lower.contains(query_lower) {
        return Some(3);
    }
    if !terms_lower.is_empty() {
        let path_lower = rel_path.to_lowercase();
        if terms_lower.iter().all(|t| path_lower.contains(t.as_str())) {
            return Some(4);
        }
    }
    None
}

fn icon_for_path(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "folder-symbolic".to_string();
    }
    let (content_type, _uncertain) = gio::content_type_guess(Some(name), &[]);
    let icon = gio::content_type_get_symbolic_icon(&content_type);
    if let Some(themed) = icon.downcast_ref::<gio::ThemedIcon>() {
        if let Some(first) = themed.names().first() {
            return first.to_string();
        }
    }
    "text-x-generic-symbolic".to_string()
}

fn format_parent_subtitle(path: &Path, home: Option<&Path>) -> String {
    let Some(parent) = path.parent() else {
        return String::new();
    };
    if let Some(h) = home {
        if let Ok(rel) = parent.strip_prefix(h) {
            if rel.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", rel.display());
        }
    }
    parent.display().to_string()
}

pub fn search_files_in(
    roots: &[PathBuf],
    home: Option<&Path>,
    query: &str,
    terms: &[String],
    limit: usize,
) -> Vec<Result> {
    let query_lower = query.trim().to_lowercase();
    if query_lower.is_empty() || limit == 0 {
        return Vec::new();
    }
    let terms_lower: Vec<String> = terms
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let include_hidden = query_lower.starts_with('.');

    let started = Instant::now();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    let mut visited_entries: usize = 0;
    let mut hits: Vec<ScoredHit> = Vec::new();

    for root in roots {
        if root.is_dir() && visited_dirs.insert(root.clone()) {
            queue.push_back((root.clone(), 0));
        }
    }

    while let Some((dir, depth)) = queue.pop_front() {
        if visited_entries >= MAX_VISITED || started.elapsed() >= MAX_DURATION {
            break;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited_entries += 1;
            if visited_entries >= MAX_VISITED || started.elapsed() >= MAX_DURATION {
                break;
            }
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if !seen_paths.insert(path.clone()) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let is_dir = ft.is_dir();

            let rel_path = home
                .and_then(|h| path.strip_prefix(h).ok())
                .map(|r| r.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());

            if let Some(score) = match_score(&name, &rel_path, &query_lower, &terms_lower) {
                hits.push(ScoredHit {
                    score,
                    depth,
                    name: name.to_string(),
                    path: path.clone(),
                    is_dir,
                });
            }

            if is_dir && depth < MAX_DEPTH && !should_skip_dir(&name, include_hidden) {
                if visited_dirs.insert(path.clone()) {
                    queue.push_back((path, depth + 1));
                }
            }
        }
    }

    hits.sort_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then(a.depth.cmp(&b.depth))
            .then(a.name.len().cmp(&b.name.len()))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    hits.truncate(limit.max(1));

    hits.into_iter()
        .enumerate()
        .map(|(index, hit)| {
            let uri = gio::File::for_path(&hit.path).uri().to_string();
            let subtitle = format_parent_subtitle(&hit.path, home);
            let icon_name = icon_for_path(&hit.name, hit.is_dir);
            Result {
                category: "file".to_string(),
                label: category_label("file"),
                title: hit.name,
                subtitle,
                gicon_str: None,
                gicon_variant: None,
                icon_name,
                payload: Payload::Uri(uri),
                rank: index as i32,
                unlimited: false,
                closes_window: true,
                artwork: String::new(),
            }
        })
        .collect()
}

pub fn search_files(query: &str, terms: &[String], limit: usize) -> Vec<Result> {
    let (roots, home) = search_roots();
    search_files_in(&roots, home.as_deref(), query, terms, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlight-files-test-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ranks_exact_prefix_word_and_contains_matches() {
        let root = make_temp_dir("rank");
        fs::write(root.join("report.txt"), b"x").unwrap();
        fs::write(root.join("report-2026.txt"), b"x").unwrap();
        fs::write(root.join("annual_report.txt"), b"x").unwrap();
        fs::write(root.join("myreport.txt"), b"x").unwrap();

        let res = search_files_in(
            std::slice::from_ref(&root),
            Some(&root),
            "report",
            &["report".to_string()],
            10,
        );
        let titles: Vec<&str> = res.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles[0], "report.txt");
        assert_eq!(titles[1], "report-2026.txt");
        assert!(titles.contains(&"annual_report.txt"));
        assert!(titles.contains(&"myreport.txt"));

        let exact = search_files_in(
            std::slice::from_ref(&root),
            Some(&root),
            "report.txt",
            &["report.txt".to_string()],
            10,
        );
        assert_eq!(exact[0].title, "report.txt");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn supports_japanese_multi_term_and_skips_build_dirs() {
        let root = make_temp_dir("jp-skip");
        let docs = root.join("Documents");
        let git_dir = root.join(".git");
        let target_dir = root.join("target");
        let nm_dir = root.join("node_modules");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        fs::create_dir_all(&nm_dir).unwrap();

        fs::write(docs.join("議事録.md"), b"x").unwrap();
        fs::write(git_dir.join("議事録-hidden.md"), b"x").unwrap();
        fs::write(target_dir.join("議事録-build.md"), b"x").unwrap();
        fs::write(nm_dir.join("議事録-pkg.md"), b"x").unwrap();

        let res = search_files_in(
            std::slice::from_ref(&root),
            Some(&root),
            "Documents 議事録",
            &["Documents".to_string(), "議事録".to_string()],
            10,
        );
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].title, "議事録.md");
        assert_eq!(res[0].subtitle, "~/Documents");
        assert_eq!(res[0].category, "file");

        let dir_res = search_files_in(
            std::slice::from_ref(&root),
            Some(&root),
            "Documents",
            &["Documents".to_string()],
            10,
        );
        assert_eq!(dir_res[0].icon_name, "folder-symbolic");

        let _ = fs::remove_dir_all(&root);
    }
}
