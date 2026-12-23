//! Deterministic MV3 service worker fingerprint & manifest rewriter for
//! `youtube-desktop`'s extension directory (replaces `prepare_extension.py`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BuildInfo {
    pub digest: String,
    pub generated_entry: String,
    pub original_entry: String,
}

fn collect_regular_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| e.to_string())?;
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if meta.file_type().is_symlink() {
                return Err("symlink found in source tree".to_string());
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((rel, path));
            } else {
                return Err("non-regular file found".to_string());
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

pub fn prepare_extension(directory: &Path) -> Result<BuildInfo, String> {
    let root_meta = fs::symlink_metadata(directory).map_err(|_| {
        "directory must be real non-symlink directory".to_string()
    })?;
    if !root_meta.is_dir() || root_meta.file_type().is_symlink() {
        return Err("directory must be real non-symlink directory".to_string());
    }
    let root_resolved = fs::canonicalize(directory).map_err(|e| e.to_string())?;

    let build_info = directory.join("build-info.json");
    if fs::symlink_metadata(&build_info).is_ok() {
        return Err("already prepared".to_string());
    }

    let manifest_path = directory.join("manifest.json");
    let man_meta = fs::symlink_metadata(&manifest_path)
        .map_err(|_| "manifest.json must be real regular non-symlink file".to_string())?;
    if !man_meta.is_file() || man_meta.file_type().is_symlink() {
        return Err("manifest.json must be real regular non-symlink file".to_string());
    }

    let manifest_bytes = fs::read(&manifest_path).map_err(|e| e.to_string())?;
    let mut manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| "manifest.json must be valid UTF-8 JSON".to_string())?;
    let manifest_obj = manifest
        .as_object_mut()
        .ok_or_else(|| "manifest.json must be a dict".to_string())?;
    let background_obj = manifest_obj
        .get("background")
        .and_then(|b| b.as_object())
        .ok_or_else(|| "manifest background must be dict".to_string())?;
    let entry = background_obj
        .get("service_worker")
        .and_then(|s| s.as_str())
        .ok_or_else(|| "service_worker must be string".to_string())?
        .to_string();

    if entry.contains('/') || entry.contains('\\') {
        return Err("service_worker must be a root basename".to_string());
    }
    if entry.contains(':') || entry.contains('?') || entry.contains('#') {
        return Err("entry must not contain colon/query/fragment".to_string());
    }
    if entry.is_empty() || entry == "." || entry == ".." {
        return Err("entry must not have empty, '.' or '..' segments".to_string());
    }

    let entry_path = directory.join(&entry);
    let entry_meta = fs::symlink_metadata(&entry_path)
        .map_err(|_| "entry file must be real regular non-symlink file".to_string())?;
    if !entry_meta.is_file() || entry_meta.file_type().is_symlink() {
        return Err("entry file must be real regular non-symlink file".to_string());
    }
    let entry_resolved = fs::canonicalize(&entry_path).map_err(|e| e.to_string())?;
    if !entry_resolved.starts_with(&root_resolved) {
        return Err("resolved entry path must be within resolved root".to_string());
    }

    let source_files = collect_regular_files(directory)?;
    let mut hasher = Sha256::new();
    for (rel_path, file_path) in source_files {
        let path_bytes = rel_path.as_bytes();
        let content_bytes = fs::read(&file_path).map_err(|e| e.to_string())?;
        hasher.update((path_bytes.len() as u64).to_be_bytes());
        hasher.update(path_bytes);
        hasher.update((content_bytes.len() as u64).to_be_bytes());
        hasher.update(&content_bytes);
    }
    let digest = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();

    let generated_name = format!("background-{}.js", &digest[..20]);
    let generated_path = directory.join(&generated_name);
    if fs::symlink_metadata(&generated_path).is_ok() {
        return Err("generated path already exists".to_string());
    }

    let original_bytes = fs::read(&entry_path).map_err(|e| e.to_string())?;
    fs::write(&generated_path, original_bytes).map_err(|e| e.to_string())?;

    if let Some(bg) = manifest
        .as_object_mut()
        .and_then(|o| o.get_mut("background"))
        .and_then(|b| b.as_object_mut())
    {
        bg.insert(
            "service_worker".to_string(),
            serde_json::Value::String(generated_name.clone()),
        );
    }

    let encoded_manifest =
        serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())? + "\n";
    fs::write(&manifest_path, encoded_manifest).map_err(|e| e.to_string())?;

    let info = BuildInfo {
        digest,
        generated_entry: generated_name,
        original_entry: entry,
    };
    let encoded_info = serde_json::to_string_pretty(&info).map_err(|e| e.to_string())? + "\n";
    fs::write(&build_info, encoded_info).map_err(|e| e.to_string())?;
    Ok(info)
}

pub fn set_manifest_key(manifest_path: &Path, key: &str) -> Result<(), String> {
    let raw = fs::read_to_string(manifest_path).map_err(|e| e.to_string())?;
    let mut val: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let obj = val
        .as_object_mut()
        .ok_or_else(|| "manifest must be JSON object".to_string())?;
    obj.insert("key".to_string(), serde_json::Value::String(key.to_string()));
    let encoded = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())? + "\n";
    fs::write(manifest_path, encoded).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        println!(
            "usage: youtube-prepare-extension (<directory> | --set-manifest-key <manifest.json> <key>)"
        );
        return if args.is_empty() {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        };
    }

    if args[0] == "--set-manifest-key" {
        if args.len() != 3 {
            eprintln!("expected --set-manifest-key <manifest.json> <key>");
            return ExitCode::from(2);
        }
        return match set_manifest_key(Path::new(&args[1]), &args[2]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err}");
                ExitCode::from(1)
            }
        };
    }

    if args.len() != 1 {
        eprintln!("expected single <directory> argument");
        return ExitCode::from(2);
    }
    match prepare_extension(Path::new(&args[0])) {
        Ok(info) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string())
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fixture(root: &Path, reverse: bool) {
        fs::create_dir_all(root).unwrap();
        let manifest = serde_json::json!({
            "manifest_version": 3,
            "version": "1.0.1",
            "key": "fixture",
            "permissions": ["storage"],
            "content_scripts": [{"matches": ["<all_urls>"], "js": ["content.js"], "css": ["style.css"]}],
            "options_page": "options.html",
            "background": {"service_worker": "background.js"},
        });
        let mut assets = vec![
            ("background.js", b"importScripts('provider.js');\n".as_slice()),
            ("provider.js", b"const provider = {};\n".as_slice()),
            ("content.js", b"console.log('content');\n".as_slice()),
            ("style.css", b"body { color: black; }\n".as_slice()),
            ("options.html", b"<html><body>options</body></html>\n".as_slice()),
        ];
        if reverse {
            assets.reverse();
        }
        for (name, bytes) in assets {
            fs::write(root.join(name), bytes).unwrap();
        }
        fs::write(
            root.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap() + "\n",
        )
        .unwrap();
    }

    #[test]
    fn deterministic_digest_and_dependency_sensitivity() {
        let td1 = tempfile::tempdir().unwrap();
        let td2 = tempfile::tempdir().unwrap();
        let r1 = td1.path().join("ext1");
        let r2 = td2.path().join("ext2");
        fixture(&r1, false);
        fixture(&r2, true);
        let m1 = prepare_extension(&r1).unwrap();
        let m2 = prepare_extension(&r2).unwrap();
        assert_eq!(m1, m2);

        let td3 = tempfile::tempdir().unwrap();
        let r3 = td3.path().join("ext3");
        fixture(&r3, false);
        fs::write(r3.join("provider.js"), b"const provider = {x:1};\n").unwrap();
        let m3 = prepare_extension(&r3).unwrap();
        assert_ne!(m1.digest, m3.digest);
        assert_ne!(m1.generated_entry, m3.generated_entry);
        assert!(r1.join(&m1.generated_entry).is_file());
        assert!(prepare_extension(&r1).is_err());
    }

    #[test]
    fn rejects_invalid_entries_and_symlinks() {
        for bad in ["../outside.js", "/abs.js", "sub/bg.js", "bad\\entry.js", "missing.js"] {
            let td = tempfile::tempdir().unwrap();
            let r = td.path().join("ext");
            fixture(&r, false);
            let mut m: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(r.join("manifest.json")).unwrap()).unwrap();
            m["background"]["service_worker"] = serde_json::Value::String(bad.to_string());
            fs::write(
                r.join("manifest.json"),
                serde_json::to_string_pretty(&m).unwrap(),
            )
            .unwrap();
            assert!(prepare_extension(&r).is_err(), "expected error for {bad}");
        }

        let td = tempfile::tempdir().unwrap();
        let ext = td.path().join("ext");
        let outside = td.path().join("outside.js");
        fs::write(&outside, b"outside\n").unwrap();
        fixture(&ext, false);
        fs::remove_file(ext.join("provider.js")).unwrap();
        symlink(&outside, ext.join("provider.js")).unwrap();
        assert!(prepare_extension(&ext).is_err());
    }
}
