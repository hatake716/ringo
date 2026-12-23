use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::file_ops::{absolute_lexical, entry_exists, unique_name_in};
use crate::OpsError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractMode {
    Smart,
    Subfolder,
}

const COMPOUND_ARCHIVE_SUFFIXES: &[&str] = &[
    ".tar.gz",
    ".tar.bz2",
    ".tar.xz",
    ".tar.zst",
    ".tar.lzma",
    ".tar.lz",
    ".tar.z",
];

const SINGLE_STREAM_EXTENSIONS: &[&str] = &["gz", "bz2", "xz", "zst", "lzma", "lz"];

const SINGLE_ARCHIVE_EXTENSIONS: &[&str] = &[
    "zip", "tar", "tgz", "tbz", "tbz2", "txz", "tzst", "tlz", "gz", "bz2", "xz", "zst", "lzma",
    "lz", "7z", "rar", "cpio", "cab", "jar", "iso",
];

pub fn is_supported_archive(path: &Path) -> bool {
    if path.is_dir() {
        return false;
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    for suffix in COMPOUND_ARCHIVE_SUFFIXES {
        if lower.ends_with(suffix) && lower.len() > suffix.len() {
            return true;
        }
    }
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    SINGLE_ARCHIVE_EXTENSIONS.contains(&ext_lower.as_str()) && lower.len() > ext_lower.len() + 1
}

pub fn is_single_stream_archive(path: &Path) -> bool {
    if path.is_dir() {
        return false;
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    for suffix in COMPOUND_ARCHIVE_SUFFIXES {
        if lower.ends_with(suffix) {
            return false;
        }
    }
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    SINGLE_STREAM_EXTENSIONS.contains(&ext_lower.as_str()) && lower.len() > ext_lower.len() + 1
}

pub fn is_auto_extract_archive(path: &Path) -> bool {
    if !is_supported_archive(path) {
        return false;
    }
    let ext_lower = path
        .extension()
        .and_then(OsStr::to_str)
        .map(|s| s.to_ascii_lowercase());
    !matches!(ext_lower.as_deref(), Some("jar" | "iso"))
}

pub fn default_compress_stem(sources: &[PathBuf]) -> String {
    if sources.len() != 1 {
        return "Archive".to_string();
    }
    let path = &sources[0];
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return "Archive".to_string();
    };
    if name.is_empty() {
        return "Archive".to_string();
    }
    if path.is_dir() || (name.starts_with('.') && !name[1..].contains('.')) {
        return name.to_string();
    }
    let lower = name.to_ascii_lowercase();
    for suffix in COMPOUND_ARCHIVE_SUFFIXES {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return name[..name.len() - suffix.len()].to_string();
        }
    }
    path.file_stem()
        .and_then(OsStr::to_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
        .to_string()
}

pub fn unique_archive_dest(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let trimmed_stem = stem.trim();
    let base = if trimmed_stem.is_empty() {
        "Archive"
    } else {
        trimmed_stem
    };
    let norm_ext = if ext.is_empty() || ext.starts_with('.') {
        ext.to_string()
    } else {
        format!(".{ext}")
    };
    let direct = dir.join(format!("{base}{norm_ext}"));
    if !entry_exists(&direct) {
        return direct;
    }
    for n in 2u64.. {
        let candidate = dir.join(format!("{base} {n}{norm_ext}"));
        if !entry_exists(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

pub(crate) fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Archive".to_string());
    let lower = name.to_ascii_lowercase();
    for suffix in COMPOUND_ARCHIVE_SUFFIXES {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return name[..name.len() - suffix.len()].to_string();
        }
    }
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Archive".to_string())
}

fn utf8_locale_env() -> Option<&'static str> {
    let active = std::env::var("LC_ALL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LANG").ok());
    match active.as_deref() {
        None | Some("") | Some("C") | Some("POSIX") => Some("C.UTF-8"),
        _ => None,
    }
}

fn apply_utf8_locale(cmd: &mut Command) {
    if let Some(loc) = utf8_locale_env() {
        cmd.env("LC_ALL", loc);
    }
}

pub fn build_compress_args(
    archive_dest: &Path,
    base_dir: &Path,
    rel_names: &[&str],
) -> Vec<String> {
    let mut args = vec![
        "-acf".to_string(),
        archive_dest.to_string_lossy().into_owned(),
        "-C".to_string(),
        base_dir.to_string_lossy().into_owned(),
        "--".to_string(),
    ];
    for rel in rel_names {
        args.push((*rel).to_string());
    }
    args
}

pub fn build_extract_args(archive_path: &Path, dest_dir: &Path) -> Vec<String> {
    vec![
        "-xf".to_string(),
        archive_path.to_string_lossy().into_owned(),
        "-C".to_string(),
        dest_dir.to_string_lossy().into_owned(),
        "--".to_string(),
    ]
}

fn run_bsdtar(args: &[String]) -> Result<std::process::Output, OpsError> {
    let mut cmd = Command::new("bsdtar");
    apply_utf8_locale(&mut cmd);
    let output = cmd
        .args(args)
        .output()
        .map_err(|err| OpsError(format!("Failed to invoke bsdtar: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if stderr.is_empty() {
            format!("bsdtar failed with status {}", output.status)
        } else {
            format!("bsdtar failed: {stderr}")
        };
        return Err(OpsError(msg));
    }
    Ok(output)
}

fn common_ancestor_dir(paths: &[PathBuf]) -> Result<PathBuf, OpsError> {
    let first_parent = paths[0]
        .parent()
        .ok_or_else(|| OpsError("Source path has no parent directory".into()))?;
    let mut common = first_parent.to_path_buf();
    for p in &paths[1..] {
        let parent = p
            .parent()
            .ok_or_else(|| OpsError("Source path has no parent directory".into()))?;
        while !parent.starts_with(&common) {
            if !common.pop() {
                common = PathBuf::from("/");
                break;
            }
        }
    }
    Ok(common)
}

pub fn compress_paths(sources: &[PathBuf], archive_dest: &Path) -> Result<PathBuf, OpsError> {
    if sources.is_empty() {
        return Err(OpsError("No source paths provided for compression".into()));
    }

    let mut abs_sources = Vec::with_capacity(sources.len());
    for src in sources {
        let _ = fs::symlink_metadata(src)?;
        abs_sources.push(absolute_lexical(src)?);
    }

    let abs_dest = absolute_lexical(archive_dest)?;
    for src in &abs_sources {
        if abs_dest == *src || abs_dest.starts_with(src) {
            return Err(OpsError(format!(
                "Archive destination cannot be inside source path: {}",
                abs_dest.display()
            )));
        }
    }

    if let Some(parent) = abs_dest.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }

    let base_dir = common_ancestor_dir(&abs_sources)?;
    let mut rel_strings = Vec::with_capacity(abs_sources.len());
    for src in &abs_sources {
        let rel = src
            .strip_prefix(&base_dir)
            .map_err(|_| OpsError("Failed to compute relative path for compression".into()))?;
        let rel_str = rel
            .to_str()
            .ok_or_else(|| OpsError("Non-UTF-8 path in archive source".into()))?;
        rel_strings.push(rel_str.to_string());
    }
    let rel_refs: Vec<&str> = rel_strings.iter().map(String::as_str).collect();
    let args = build_compress_args(&abs_dest, &base_dir, &rel_refs);

    let existed_before = entry_exists(&abs_dest);
    if let Err(err) = run_bsdtar(&args) {
        if !existed_before {
            let _ = fs::remove_file(&abs_dest);
        }
        return Err(err);
    }

    Ok(abs_dest)
}

/// Analyzes `bsdtar -tf` output to determine if all entries share a single top-level directory.
fn detect_single_top_dir(listing: &str) -> Result<Option<String>, OpsError> {
    let mut top_name: Option<String> = None;
    let mut saw_dir_syntax = false;

    for raw_line in listing.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let mut trimmed = line;
        while let Some(rest) = trimmed.strip_prefix("./") {
            trimmed = rest;
        }
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        for comp in Path::new(trimmed).components() {
            if matches!(comp, Component::RootDir | Component::ParentDir) {
                return Err(OpsError(format!(
                    "Archive entry contains unsafe path component: {line}"
                )));
            }
        }

        let has_slash = trimmed.contains('/');
        let first = trimmed.split('/').next().unwrap_or("");
        if first.is_empty() || first == "." || first == ".." {
            continue;
        }
        if has_slash {
            saw_dir_syntax = true;
        }
        match &top_name {
            None => top_name = Some(first.to_string()),
            Some(existing) if existing == first => {}
            Some(_) => return Ok(None),
        }
    }

    if saw_dir_syntax {
        Ok(top_name)
    } else {
        Ok(None)
    }
}

fn extract_single_stream(
    abs_archive: &Path,
    base_dir: &Path,
    mode: ExtractMode,
) -> Result<PathBuf, OpsError> {
    let stem = archive_stem(abs_archive);
    let (out_file, created_dir, return_path) = match mode {
        ExtractMode::Smart => {
            let file = unique_name_in(base_dir, &stem, false);
            (file.clone(), None, file)
        }
        ExtractMode::Subfolder => {
            let target_dir = unique_name_in(base_dir, &stem, true);
            fs::create_dir_all(&target_dir)?;
            let file = target_dir.join(&stem);
            (file, Some(target_dir.clone()), target_dir)
        }
    };

    let cleanup = |out_file: &Path, created_dir: Option<&Path>| {
        let _ = fs::remove_file(out_file);
        if let Some(dir) = created_dir {
            let _ = fs::remove_dir_all(dir);
        }
    };

    let file = match File::create(&out_file) {
        Ok(f) => f,
        Err(err) => {
            cleanup(&out_file, created_dir.as_deref());
            return Err(err.into());
        }
    };

    let mut cmd = Command::new("bsdcat");
    apply_utf8_locale(&mut cmd);
    let output = match cmd
        .arg("--")
        .arg(abs_archive)
        .stdout(Stdio::from(file))
        .stderr(Stdio::piped())
        .output()
    {
        Ok(out) => out,
        Err(err) => {
            cleanup(&out_file, created_dir.as_deref());
            return Err(OpsError(format!("Failed to invoke bsdcat: {err}")));
        }
    };

    if !output.status.success() {
        cleanup(&out_file, created_dir.as_deref());
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if stderr.is_empty() {
            format!("bsdcat failed with status {}", output.status)
        } else {
            format!("bsdcat failed: {stderr}")
        };
        return Err(OpsError(msg));
    }

    Ok(return_path)
}

pub fn extract_archive_with_mode(
    archive_path: &Path,
    dest_dir: Option<&Path>,
    mode: ExtractMode,
) -> Result<PathBuf, OpsError> {
    let meta = fs::metadata(archive_path)?;
    if !meta.is_file() {
        return Err(OpsError(format!(
            "Archive path is not a regular file: {}",
            archive_path.display()
        )));
    }
    let abs_archive = absolute_lexical(archive_path)?;

    let base_dir = match dest_dir {
        Some(dir) => {
            if !dir.exists() {
                fs::create_dir_all(dir)?;
            }
            absolute_lexical(dir)?
        }
        None => abs_archive
            .parent()
            .ok_or_else(|| OpsError("Archive has no parent directory".into()))?
            .to_path_buf(),
    };

    let list_args = vec![
        "-tf".to_string(),
        abs_archive.to_string_lossy().into_owned(),
        "--".to_string(),
    ];
    let list_out = match run_bsdtar(&list_args) {
        Ok(out) => out,
        Err(err) => {
            if is_single_stream_archive(&abs_archive) {
                return extract_single_stream(&abs_archive, &base_dir, mode);
            }
            return Err(err);
        }
    };
    let listing = String::from_utf8_lossy(&list_out.stdout);
    let single_top = detect_single_top_dir(&listing)?;

    if mode == ExtractMode::Smart {
        if let Some(top) = single_top {
            let candidate = base_dir.join(&top);
            if !entry_exists(&candidate) {
                let args = build_extract_args(&abs_archive, &base_dir);
                run_bsdtar(&args)?;
                return Ok(candidate);
            }
        }
    }

    let stem = archive_stem(&abs_archive);
    let target_dir = unique_name_in(&base_dir, &stem, true);
    fs::create_dir_all(&target_dir)?;
    let args = build_extract_args(&abs_archive, &target_dir);
    if let Err(err) = run_bsdtar(&args) {
        let _ = fs::remove_dir_all(&target_dir);
        return Err(err);
    }
    Ok(target_dir)
}

pub fn extract_archive(archive_path: &Path, dest_dir: Option<&Path>) -> Result<PathBuf, OpsError> {
    extract_archive_with_mode(archive_path, dest_dir, ExtractMode::Smart)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn tool_on_path(name: &str) -> bool {
        let Some(path_var) = std::env::var_os("PATH") else {
            return false;
        };
        std::env::split_paths(&path_var).any(|dir| dir.join(name).is_file())
    }

    fn bsdtar_on_path() -> bool {
        tool_on_path("bsdtar")
    }

    #[test]
    fn supported_archive_detection_and_arg_construction() {
        assert!(is_supported_archive(Path::new("/tmp/foo.zip")));
        assert!(is_supported_archive(Path::new("/tmp/foo.tar.gz")));
        assert!(is_supported_archive(Path::new("/tmp/foo.TAR.XZ")));
        assert!(is_supported_archive(Path::new("/tmp/foo.7z")));
        assert!(is_supported_archive(Path::new("/tmp/foo.tar.zst")));
        assert!(is_supported_archive(Path::new("/tmp/app.jar")));
        assert!(is_supported_archive(Path::new("/tmp/disk.iso")));
        assert!(!is_supported_archive(Path::new("/tmp/notes.txt")));
        assert!(!is_supported_archive(Path::new("/tmp/.zip")));

        assert!(is_auto_extract_archive(Path::new("/tmp/foo.zip")));
        assert!(is_auto_extract_archive(Path::new("/tmp/foo.tar.gz")));
        assert!(is_auto_extract_archive(Path::new("/tmp/foo.7z")));
        assert!(is_auto_extract_archive(Path::new("/tmp/notes.txt.gz")));
        assert!(!is_auto_extract_archive(Path::new("/tmp/app.jar")));
        assert!(!is_auto_extract_archive(Path::new("/tmp/disk.iso")));
        assert!(!is_auto_extract_archive(Path::new("/tmp/notes.txt")));

        assert!(is_single_stream_archive(Path::new("/tmp/notes.txt.gz")));
        assert!(is_single_stream_archive(Path::new("/tmp/data.xz")));
        assert!(is_single_stream_archive(Path::new("/tmp/data.BZ2")));
        assert!(is_single_stream_archive(Path::new("/tmp/data.zst")));
        assert!(!is_single_stream_archive(Path::new("/tmp/foo.tar.gz")));
        assert!(!is_single_stream_archive(Path::new("/tmp/foo.tar.xz")));
        assert!(!is_single_stream_archive(Path::new("/tmp/foo.zip")));
        assert!(!is_single_stream_archive(Path::new("/tmp/.gz")));

        // Leading-dash filenames must appear strictly after `--`.
        let c_args = build_compress_args(
            Path::new("/tmp/out.zip"),
            Path::new("/tmp/work"),
            &["-evil.txt", "--checkpoint-action=exec=sh"],
        );
        let sep_idx = c_args.iter().position(|a| a == "--").unwrap();
        assert_eq!(&c_args[sep_idx + 1..], &["-evil.txt", "--checkpoint-action=exec=sh"]);
        assert_eq!(&c_args[..sep_idx], &["-acf", "/tmp/out.zip", "-C", "/tmp/work"]);

        let e_args = build_extract_args(Path::new("/tmp/in.zip"), Path::new("/tmp/out"));
        assert!(e_args.contains(&"--".to_string()));
        assert!(e_args.contains(&"-xf".to_string()));
        assert!(e_args.contains(&"-C".to_string()));

        assert_eq!(archive_stem(Path::new("/tmp/foo.tar.gz")), "foo");
        assert_eq!(archive_stem(Path::new("/tmp/my.bundle.zip")), "my.bundle");
    }

    #[test]
    fn compress_stem_and_unique_dest() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("notes.txt");
        let tgz = dir.path().join("bundle.tar.gz");
        let dotfile = dir.path().join(".env");
        let folder = dir.path().join("my.project");
        fs::write(&file, b"hi").unwrap();
        fs::write(&tgz, b"tg").unwrap();
        fs::write(&dotfile, b"k=v").unwrap();
        fs::create_dir(&folder).unwrap();

        assert_eq!(default_compress_stem(std::slice::from_ref(&file)), "notes");
        assert_eq!(default_compress_stem(std::slice::from_ref(&tgz)), "bundle");
        assert_eq!(default_compress_stem(std::slice::from_ref(&dotfile)), ".env");
        assert_eq!(default_compress_stem(std::slice::from_ref(&folder)), "my.project");
        assert_eq!(default_compress_stem(&[file.clone(), dotfile]), "Archive");
        assert_eq!(default_compress_stem(&[]), "Archive");

        let dest1 = unique_archive_dest(dir.path(), "report", ".tar.gz");
        assert_eq!(dest1, dir.path().join("report.tar.gz"));
        fs::write(&dest1, b"1").unwrap();

        let dest2 = unique_archive_dest(dir.path(), "report", ".tar.gz");
        assert_eq!(dest2, dir.path().join("report 2.tar.gz"));
        fs::write(&dest2, b"2").unwrap();

        let dest3 = unique_archive_dest(dir.path(), "report", "tar.gz");
        assert_eq!(dest3, dir.path().join("report 3.tar.gz"));

        let fallback = unique_archive_dest(dir.path(), "   ", ".zip");
        assert_eq!(fallback, dir.path().join("Archive.zip"));
    }

    #[test]
    fn smart_top_dir_detection() {
        assert_eq!(
            detect_single_top_dir("proj/\nproj/a.txt\nproj/sub/b.txt\n").unwrap(),
            Some("proj".to_string())
        );
        assert_eq!(
            detect_single_top_dir("./proj/a.txt\n./proj/b.txt\n").unwrap(),
            Some("proj".to_string())
        );
        assert_eq!(detect_single_top_dir("a.txt\nb.txt\n").unwrap(), None);
        assert_eq!(detect_single_top_dir("single.txt\n").unwrap(), None);
        assert!(detect_single_top_dir("../escape.txt\n").is_err());
    }

    #[test]
    fn compress_rejects_dest_inside_source() {
        let dir = TempDir::new().unwrap();
        let src_folder = dir.path().join("pkg");
        fs::create_dir(&src_folder).unwrap();
        assert!(compress_paths(std::slice::from_ref(&src_folder), &src_folder.join("out.zip")).is_err());
        assert!(compress_paths(std::slice::from_ref(&src_folder), &src_folder).is_err());
    }

    #[test]
    fn compress_and_extract_roundtrip_if_bsdtar_available() {
        if !bsdtar_on_path() {
            eprintln!("skipping bsdtar execution test: bsdtar not found in sandbox PATH");
            return;
        }
        let dir = TempDir::new().unwrap();
        let src_folder = dir.path().join("pkg");
        fs::create_dir(&src_folder).unwrap();
        fs::write(src_folder.join("-dash.txt"), b"safe payload").unwrap();
        fs::write(src_folder.join("テスト.txt"), "こんにちは".as_bytes()).unwrap();

        let archive = dir.path().join("pkg.zip");
        compress_paths(std::slice::from_ref(&src_folder), &archive).unwrap();
        assert!(archive.is_file());

        // Single top-level dir collides with `pkg`, so smart extract creates `pkg 2`
        let extracted_colliding = extract_archive(&archive, None).unwrap();
        assert_eq!(extracted_colliding, dir.path().join("pkg 2"));
        assert_eq!(
            fs::read(extracted_colliding.join("pkg/-dash.txt")).unwrap(),
            b"safe payload"
        );
        assert_eq!(
            fs::read(extracted_colliding.join("pkg/テスト.txt")).unwrap(),
            "こんにちは".as_bytes()
        );

        // Fresh destination has no collision, extracts directly to `out/pkg`
        let fresh_dest = dir.path().join("out");
        let extracted_clean = extract_archive(&archive, Some(&fresh_dest)).unwrap();
        assert_eq!(extracted_clean, fresh_dest.join("pkg"));
        assert_eq!(
            fs::read(extracted_clean.join("-dash.txt")).unwrap(),
            b"safe payload"
        );

        // Subfolder mode always wraps inside a new subfolder even without collision
        let sub_dest = dir.path().join("sub_out");
        let extracted_sub =
            extract_archive_with_mode(&archive, Some(&sub_dest), ExtractMode::Subfolder).unwrap();
        assert_eq!(extracted_sub, sub_dest.join("pkg"));
        assert_eq!(
            fs::read(extracted_sub.join("pkg/-dash.txt")).unwrap(),
            b"safe payload"
        );

        // Multi-file roundtrip across supported formats
        let f1 = dir.path().join("one.txt");
        let f2 = dir.path().join("-two.txt");
        fs::write(&f1, b"1").unwrap();
        fs::write(&f2, b"2").unwrap();
        for ext in [".tar.gz", ".tar.xz", ".tar.zst", ".7z"] {
            let out_archive = dir.path().join(format!("bundle{ext}"));
            compress_paths(&[f1.clone(), f2.clone()], &out_archive).unwrap();
            let flat_out = dir.path().join(format!("flat_{}", ext.trim_start_matches('.')));
            let extracted_flat = extract_archive(&out_archive, Some(&flat_out)).unwrap();
            assert_eq!(extracted_flat, flat_out.join("bundle"));
            assert_eq!(fs::read(extracted_flat.join("one.txt")).unwrap(), b"1");
            assert_eq!(fs::read(extracted_flat.join("-two.txt")).unwrap(), b"2");
        }
    }

    #[test]
    fn extract_single_stream_gz_if_bsdcat_available() {
        if !bsdtar_on_path() || !tool_on_path("bsdcat") {
            eprintln!("skipping bsdcat execution test: bsdtar/bsdcat not found in sandbox PATH");
            return;
        }
        // gzip.compress(b"hello\n", mtime=0)
        const HELLO_GZ: &[u8] = &[
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0xcb, 0x48, 0xcd, 0xc9,
            0xc9, 0xe7, 0x02, 0x00, 0x20, 0x30, 0x3a, 0x36, 0x06, 0x00, 0x00, 0x00,
        ];
        let dir = TempDir::new().unwrap();
        let gz_path = dir.path().join("note.txt.gz");
        fs::write(&gz_path, HELLO_GZ).unwrap();

        let extracted = extract_archive(&gz_path, None).unwrap();
        assert_eq!(extracted, dir.path().join("note.txt"));
        assert_eq!(fs::read(&extracted).unwrap(), b"hello\n");

        let sub_dest = dir.path().join("sub");
        let extracted_sub =
            extract_archive_with_mode(&gz_path, Some(&sub_dest), ExtractMode::Subfolder).unwrap();
        assert_eq!(extracted_sub, sub_dest.join("note.txt"));
        assert_eq!(fs::read(extracted_sub.join("note.txt")).unwrap(), b"hello\n");
    }
}
