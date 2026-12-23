//! `ringo-build-tool audit-core <repo-root> [--json]`
//!
//! Inventories optional vendored core packages, gnome-shell patches,
//! frozen artwork assets, and extension metadata `shell-version` arrays.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct CorePackageInfo {
    pub name: String,
    pub version: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FrozenAssetInfo {
    pub key: String,
    pub owner: String,
    pub repo: String,
    pub rev: String,
    pub policy: String,
}

#[derive(Debug, Serialize)]
pub struct ExtensionMetaInfo {
    pub path: String,
    pub uuid: String,
    pub shell_version: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct AuditReport {
    pub core_packages: Vec<CorePackageInfo>,
    pub gnome_shell_patches: Vec<String>,
    pub frozen_assets: Vec<FrozenAssetInfo>,
    pub extensions: Vec<ExtensionMetaInfo>,
}

fn extract_nix_version(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("version") {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                if let Some(rest) = rest.strip_prefix('"') {
                    if let Some(end) = rest.find('"') {
                        return Some(rest[..end].to_string());
                    }
                }
            }
        }
    }
    None
}

fn collect_metadata_files(root: &Path, dir: &Path, out: &mut Vec<ExtensionMetaInfo>) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let meta = path.join("metadata.json");
        if meta.is_file() {
            out.push(read_extension_meta(root, &meta)?);
        } else {
            let assets_meta = path.join("assets").join("metadata.json");
            if assets_meta.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("ringo-") && n.ends_with("-rs"))
            {
                out.push(read_extension_meta(root, &assets_meta)?);
            }
        }
    }
    Ok(())
}

fn read_extension_meta(root: &Path, meta_path: &Path) -> Result<ExtensionMetaInfo, String> {
    let raw = fs::read_to_string(meta_path)
        .map_err(|e| format!("{}: {e}", meta_path.display()))?;
    let val: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("{}: invalid JSON: {e}", meta_path.display()))?;
    let uuid = val
        .get("uuid")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{}: missing uuid", meta_path.display()))?
        .to_string();
    let arr = val
        .get("shell-version")
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("{}: missing shell-version array", meta_path.display()))?;
    if arr.is_empty() {
        return Err(format!("{}: empty shell-version array", meta_path.display()));
    }
    let mut shell_version = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{}: non-string shell-version entry", meta_path.display()))?;
        shell_version.push(s.to_string());
    }
    let rel = meta_path
        .strip_prefix(root)
        .unwrap_or(meta_path)
        .to_string_lossy()
        .into_owned();
    Ok(ExtensionMetaInfo {
        path: rel,
        uuid,
        shell_version,
    })
}

pub fn audit_core(repo_root: &Path) -> Result<AuditReport, String> {
    let core_pkgs_dir = repo_root.join("desktop/ringo/core/pkgs");
    let mut core_packages = Vec::new();
    if core_pkgs_dir.is_dir() {
        let mut pkg_entries: Vec<_> = fs::read_dir(&core_pkgs_dir)
            .map_err(|e| format!("{}: {e}", core_pkgs_dir.display()))?
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .collect();
        pkg_entries.sort_by_key(|e| e.file_name());
        for entry in pkg_entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let pkg_nix = entry.path().join("package.nix");
            let version = if pkg_nix.is_file() {
                let content = fs::read_to_string(&pkg_nix)
                    .map_err(|e| format!("{}: {e}", pkg_nix.display()))?;
                extract_nix_version(&content)
            } else {
                None
            };
            core_packages.push(CorePackageInfo { name, version });
        }
    }

    let patches_dir = repo_root.join("desktop/ringo/core/patches/gnome-shell");
    let mut gnome_shell_patches = Vec::new();
    if patches_dir.is_dir() {
        for entry in fs::read_dir(&patches_dir).map_err(|e| format!("{}: {e}", patches_dir.display()))? {
            let entry = entry.map_err(|e| format!("{}: {e}", patches_dir.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_file() && name.ends_with(".patch") {
                gnome_shell_patches.push(name);
            }
        }
        gnome_shell_patches.sort();
    }

    let frozen_path = repo_root.join("desktop/ringo/ui/frozen-assets.json");
    let frozen_raw = fs::read_to_string(&frozen_path)
        .map_err(|e| format!("{}: {e}", frozen_path.display()))?;
    let frozen_map: BTreeMap<String, serde_json::Value> = serde_json::from_str(&frozen_raw)
        .map_err(|e| format!("{}: invalid JSON: {e}", frozen_path.display()))?;
    let mut frozen_assets = Vec::new();
    for (key, val) in frozen_map {
        let field = |k: &str| {
            val.get(k)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| format!("{}: {key} missing {k}", frozen_path.display()))
        };
        frozen_assets.push(FrozenAssetInfo {
            owner: field("owner")?,
            repo: field("repo")?,
            rev: field("rev")?,
            policy: field("policy")?,
            key,
        });
    }

    let mut extensions = Vec::new();
    collect_metadata_files(
        repo_root,
        &repo_root.join("desktop/ringo/extensions"),
        &mut extensions,
    )?;
    extensions.sort_by(|a, b| a.uuid.cmp(&b.uuid));

    if extensions.is_empty() {
        return Err("no extension metadata.json files found".to_string());
    }

    Ok(AuditReport {
        core_packages,
        gnome_shell_patches,
        frozen_assets,
        extensions,
    })
}

pub fn run_audit_core(repo_root: &Path, json_output: bool) -> Result<(), String> {
    let report = audit_core(repo_root)?;
    if json_output {
        let out = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("JSON serialize failed: {e}"))?;
        println!("{out}");
    } else {
        println!(
            "Ringo core audit: {} vendored pkgs, {} gnome-shell patches, {} frozen assets, {} extension metadata files",
            report.core_packages.len(),
            report.gnome_shell_patches.len(),
            report.frozen_assets.len(),
            report.extensions.len()
        );
        for p in &report.gnome_shell_patches {
            println!("  patch: {p}");
        }
        for a in &report.frozen_assets {
            println!("  frozen: {} ({}/{}@{}, policy={})", a.key, a.owner, a.repo, &a.rev[..a.rev.len().min(12)], a.policy);
        }
        for e in &report.extensions {
            println!("  ext: {} [{}] ({})", e.uuid, e.shell_version.join(","), e.path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audits_minimal_repo_fixture() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        fs::create_dir_all(root.join("desktop/ringo/core/pkgs/gnome-shell")).unwrap();
        fs::write(
            root.join("desktop/ringo/core/pkgs/gnome-shell/package.nix"),
            "{\n  pname = \"gnome-shell\";\n  version = \"51.0\";\n}\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("desktop/ringo/core/patches/gnome-shell")).unwrap();
        fs::write(
            root.join("desktop/ringo/core/patches/gnome-shell/01-test.patch"),
            "# header\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("desktop/ringo/ui")).unwrap();
        fs::write(
            root.join("desktop/ringo/ui/frozen-assets.json"),
            r#"{"gtk":{"owner":"o","repo":"r","rev":"abcdef123456","hash":"sha256-x","policy":"frozen"}}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("desktop/ringo/extensions/ringo-desktop")).unwrap();
        fs::write(
            root.join("desktop/ringo/extensions/ringo-desktop/metadata.json"),
            r#"{"uuid":"desktop@ringo.local","shell-version":["51"]}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("desktop/ringo/extensions/ringo-dock-rs/assets")).unwrap();
        fs::write(
            root.join("desktop/ringo/extensions/ringo-dock-rs/assets/metadata.json"),
            r#"{"uuid":"dock@ringo.local","shell-version":["51"]}"#,
        )
        .unwrap();

        let report = audit_core(root).unwrap();
        assert_eq!(report.core_packages.len(), 1);
        assert_eq!(report.core_packages[0].version.as_deref(), Some("51.0"));
        assert_eq!(report.gnome_shell_patches, vec!["01-test.patch"]);
        assert_eq!(report.frozen_assets.len(), 1);
        assert_eq!(report.extensions.len(), 2);
    }

    #[test]
    fn audits_repo_without_vendored_core_pkgs() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        fs::create_dir_all(root.join("desktop/ringo/core/patches/gnome-shell")).unwrap();
        fs::write(
            root.join("desktop/ringo/core/patches/gnome-shell/01-test.patch"),
            "# header\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("desktop/ringo/ui")).unwrap();
        fs::write(
            root.join("desktop/ringo/ui/frozen-assets.json"),
            r#"{"gtk":{"owner":"o","repo":"r","rev":"abcdef123456","hash":"sha256-x","policy":"frozen"}}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("desktop/ringo/extensions/ringo-desktop")).unwrap();
        fs::write(
            root.join("desktop/ringo/extensions/ringo-desktop/metadata.json"),
            r#"{"uuid":"desktop@ringo.local","shell-version":["51"]}"#,
        )
        .unwrap();

        let report = audit_core(root).unwrap();
        assert!(report.core_packages.is_empty());
        assert_eq!(report.gnome_shell_patches, vec!["01-test.patch"]);
        assert_eq!(report.frozen_assets.len(), 1);
        assert_eq!(report.extensions.len(), 1);
    }
}
