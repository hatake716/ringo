//! Nix & NixOS profile generation management (`/nix/var/nix/profiles/system`, user profiles).
//!
//! Compatible with `nix-env -p <profile> --set / --list-generations / --switch-generation / --rollback / --delete-generations`
//! and `nixos-rebuild switch / boot / rollback / list-generations`.

use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Represents a single numbered profile generation (`<profile>-<N>-link`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Generation {
    pub number: u64,
    pub link_path: PathBuf,
    pub target: PathBuf,
    pub created_unix: u64,
    pub current: bool,
}

/// Parse `<name>-<num>-link` and return `num` if it matches `profile_name`.
fn parse_generation_number(file_name: &str, profile_name: &str) -> Option<u64> {
    let prefix = format!("{profile_name}-");
    let rest = file_name.strip_prefix(&prefix)?;
    let num_str = rest.strip_suffix("-link")?;
    num_str.parse::<u64>().ok()
}

/// List all generations of a Nix profile (sorted by generation number ascending).
pub fn list_generations(profile: &Path) -> io::Result<Vec<Generation>> {
    let dir = profile.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "profile path has no parent directory")
    })?;
    let profile_name = profile
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid profile name"))?;

    if !dir.exists() {
        return Ok(vec![]);
    }

    let current_num = std::fs::read_link(profile)
        .ok()
        .and_then(|t| t.file_name().and_then(|s| s.to_str()).map(String::from))
        .and_then(|name| parse_generation_number(&name, profile_name));

    let mut gens = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let fname = entry.file_name();
        let Some(fname_str) = fname.to_str() else {
            continue;
        };
        let Some(number) = parse_generation_number(fname_str, profile_name) else {
            continue;
        };
        let link_path = entry.path();
        let Ok(target) = std::fs::read_link(&link_path) else {
            continue;
        };
        let created_unix = std::fs::symlink_metadata(&link_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        gens.push(Generation {
            number,
            link_path,
            target,
            created_unix,
            current: current_num == Some(number),
        });
    }

    gens.sort_by_key(|g| g.number);
    Ok(gens)
}

/// Atomically replace symlink `link` so it points to `target` (via temp symlink + `rename`).
pub fn atomic_symlink(target: &Path, link: &Path) -> io::Result<()> {
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = link.with_file_name(format!(
        ".{}.tmp-{}-{}",
        link.file_name().unwrap_or_default().to_string_lossy(),
        pid,
        nanos
    ));
    let _ = std::fs::remove_file(&tmp);
    symlink(target, &tmp)?;
    std::fs::rename(&tmp, link)?;
    Ok(())
}

/// Create a new generation of `profile` pointing to `store_path` and atomically switch `profile` to it.
/// If the current generation already points to `store_path`, returns the current generation without creating a duplicate.
pub fn create_generation(profile: &Path, store_path: &Path) -> io::Result<Generation> {
    let dir = profile.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "profile path has no parent directory")
    })?;
    let profile_name = profile
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid profile name"))?;

    std::fs::create_dir_all(dir)?;

    let gens = list_generations(profile)?;
    if let Some(cur) = gens.iter().find(|g| g.current)
        && cur.target == store_path
    {
        return Ok(cur.clone());
    }

    let next_num = gens.iter().map(|g| g.number).max().unwrap_or(0) + 1;
    let gen_link_name = format!("{profile_name}-{next_num}-link");
    let gen_link_path = dir.join(&gen_link_name);

    atomic_symlink(store_path, &gen_link_path)?;
    atomic_symlink(Path::new(&gen_link_name), profile)?;

    let created_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    Ok(Generation {
        number: next_num,
        link_path: gen_link_path,
        target: store_path.to_path_buf(),
        created_unix,
        current: true,
    })
}

/// Switch `profile` atomically to an existing generation number.
pub fn switch_generation(profile: &Path, target_num: u64) -> io::Result<Generation> {
    let gens = list_generations(profile)?;
    let found = gens
        .into_iter()
        .find(|g| g.number == target_num)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("generation {target_num} does not exist in profile {}", profile.display()),
            )
        })?;

    let rel_name = found
        .link_path
        .file_name()
        .ok_or_else(|| io::Error::other("invalid generation link path"))?;
    atomic_symlink(Path::new(rel_name), profile)?;

    Ok(Generation {
        current: true,
        ..found
    })
}

/// Roll back `profile` to the generation immediately preceding the current generation.
pub fn rollback(profile: &Path) -> io::Result<Generation> {
    let gens = list_generations(profile)?;
    let cur_num = gens
        .iter()
        .find(|g| g.current)
        .map(|g| g.number)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no current generation for profile {}", profile.display()),
            )
        })?;

    let prev = gens
        .iter()
        .rev()
        .find(|g| g.number < cur_num)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no previous generation to roll back to before {cur_num}"),
            )
        })?;

    switch_generation(profile, prev.number)
}

/// Delete generations matching `spec` (`"old"`, `"+N"` keep last N, `"Nd"` older than N days, or explicit numbers).
pub fn delete_generations(profile: &Path, spec: &[String]) -> io::Result<Vec<u64>> {
    let gens = list_generations(profile)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut to_delete: Vec<&Generation> = Vec::new();
    for s in spec {
        if s == "old" {
            for g in &gens {
                if !g.current {
                    to_delete.push(g);
                }
            }
        } else if let Some(keep_str) = s.strip_prefix('+')
            && let Ok(keep_n) = keep_str.parse::<usize>()
        {
            let non_current: Vec<&Generation> = gens.iter().collect();
            if non_current.len() > keep_n {
                for g in &non_current[..non_current.len() - keep_n] {
                    if !g.current {
                        to_delete.push(g);
                    }
                }
            }
        } else if let Some(days_str) = s.strip_suffix('d')
            && let Ok(days) = days_str.parse::<u64>()
        {
            let cutoff = now.saturating_sub(days * 86_400);
            for g in &gens {
                if !g.current && g.created_unix < cutoff {
                    to_delete.push(g);
                }
            }
        } else if let Ok(num) = s.parse::<u64>() {
            for g in &gens {
                if g.number == num && !g.current {
                    to_delete.push(g);
                }
            }
        }
    }

    let mut deleted = Vec::new();
    for g in to_delete {
        if !deleted.contains(&g.number) {
            std::fs::remove_file(&g.link_path)?;
            deleted.push(g.number);
        }
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_profile_generation_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("system");

        let g1 = create_generation(&profile, Path::new("/nix/store/aaaa-sys1")).unwrap();
        assert_eq!(g1.number, 1);
        assert!(g1.current);

        // Creating same target is idempotent
        let g1_dup = create_generation(&profile, Path::new("/nix/store/aaaa-sys1")).unwrap();
        assert_eq!(g1_dup.number, 1);

        let g2 = create_generation(&profile, Path::new("/nix/store/bbbb-sys2")).unwrap();
        assert_eq!(g2.number, 2);

        let g3 = create_generation(&profile, Path::new("/nix/store/cccc-sys3")).unwrap();
        assert_eq!(g3.number, 3);

        let rolled = rollback(&profile).unwrap();
        assert_eq!(rolled.number, 2);
        assert_eq!(rolled.target, Path::new("/nix/store/bbbb-sys2"));

        let deleted = delete_generations(&profile, &["old".to_string()]).unwrap();
        assert_eq!(deleted, vec![1, 3]);

        let remaining = list_generations(&profile).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].number, 2);
        assert!(remaining[0].current);
    }
}
