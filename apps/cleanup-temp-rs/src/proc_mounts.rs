use crate::util::realpath_best_effort;
use rayon::prelude::*;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct ProcIndex {
    paths: Vec<String>,
    cmdlines: Vec<String>,
}

impl ProcIndex {
    pub fn from_parts(mut paths: Vec<String>, cmdlines: Vec<String>) -> Self {
        paths.sort();
        paths.dedup();
        Self { paths, cmdlines }
    }

    pub fn build(proc_root: &Path) -> Self {
        let pids: Vec<PathBuf> = match fs::read_dir(proc_root) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .map(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                        .unwrap_or(false)
                })
                .map(|e| e.path())
                .collect(),
            Err(_) => Vec::new(),
        };

        let (path_set, cmdlines) = pids
            .par_iter()
            .fold(
                || (HashSet::<String>::new(), Vec::<String>::new()),
                |(mut local_paths, mut local_cmds), base| {
                    for name in ["cwd", "exe", "root"] {
                        if let Ok(target) = fs::read_link(base.join(name)) {
                            add_proc_path(&mut local_paths, &target.to_string_lossy());
                        }
                    }
                    if let Ok(fds) = fs::read_dir(base.join("fd")) {
                        for fd in fds.flatten() {
                            if let Ok(target) = fs::read_link(fd.path()) {
                                add_proc_path(&mut local_paths, &target.to_string_lossy());
                            }
                        }
                    }
                    if let Ok(file) = fs::File::open(base.join("maps")) {
                        let mut reader = BufReader::new(file);
                        let mut buf = Vec::with_capacity(256);
                        loop {
                            buf.clear();
                            match reader.read_until(b'\n', &mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    let line = String::from_utf8_lossy(&buf);
                                    if let Some(pos) = line.find(" /") {
                                        let p = line[pos + 1..].trim_end_matches(['\n', '\r']);
                                        add_proc_path(&mut local_paths, p);
                                    }
                                }
                            }
                        }
                    }
                    if let Ok(mut bytes) = fs::read(base.join("cmdline")) {
                        for b in &mut bytes {
                            if *b == 0 {
                                *b = b' ';
                            }
                        }
                        local_cmds.push(String::from_utf8_lossy(&bytes).into_owned());
                    }
                    (local_paths, local_cmds)
                },
            )
            .reduce(
                || (HashSet::new(), Vec::new()),
                |(mut ap, mut ac), (bp, bc)| {
                    ap.extend(bp);
                    ac.extend(bc);
                    (ap, ac)
                },
            );

        let mut paths: Vec<String> = path_set.into_iter().collect();
        paths.sort();
        Self { paths, cmdlines }
    }

    pub fn in_use(&self, path: &Path) -> bool {
        let s = realpath_best_effort(path).to_string_lossy().into_owned();
        if self.paths.binary_search(&s).is_ok() {
            return true;
        }
        let prefix = if s == "/" {
            "/".to_string()
        } else {
            format!("{s}/")
        };
        let idx = self.paths.partition_point(|p| p.as_str() < prefix.as_str());
        idx < self.paths.len() && self.paths[idx].starts_with(&prefix)
    }

    pub fn mentions(&self, path: &Path) -> bool {
        let s = path.to_string_lossy();
        self.cmdlines.iter().any(|c| c.contains(s.as_ref()))
    }
}

fn add_proc_path(paths: &mut HashSet<String>, raw: &str) {
    if !raw.starts_with('/') {
        return;
    }
    let cleaned = raw.strip_suffix(" (deleted)").unwrap_or(raw);
    if cleaned != "/" {
        paths.insert(cleaned.to_string());
    }
}

fn unescape_mount(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && matches!(bytes[i + 1], b'0'..=b'7')
            && matches!(bytes[i + 2], b'0'..=b'7')
            && matches!(bytes[i + 3], b'0'..=b'7')
        {
            let val = ((bytes[i + 1] - b'0') << 6)
                | ((bytes[i + 2] - b'0') << 3)
                | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn read_mounts(mountinfo: &Path) -> Vec<(String, String)> {
    let Ok(raw) = fs::read(mountinfo) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&raw);
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let Some((sep, _)) = parts.iter().enumerate().skip(6).find(|(_, p)| **p == "-") else {
            continue;
        };
        if parts.len() > sep + 1 && parts.len() > 4 {
            out.push((unescape_mount(parts[4]), parts[sep + 1].to_string()));
        }
    }
    out
}

pub fn free_space(paths: &[String]) -> Vec<(String, (u64, u64))> {
    let mut out = Vec::new();
    let mut seen_devs = HashSet::new();
    for p in paths {
        let Ok(cstr) = CString::new(Path::new(p).as_os_str().as_bytes()) else {
            continue;
        };
        let mut vfs = MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: cstr is valid NUL-terminated and vfs points to writable statvfs struct.
        let rc = unsafe { libc::statvfs(cstr.as_ptr(), vfs.as_mut_ptr()) };
        if rc != 0 {
            continue;
        }
        // SAFETY: statvfs succeeded and initialized vfs.
        let vfs = unsafe { vfs.assume_init() };
        let Ok(meta) = fs::metadata(p) else {
            continue;
        };
        if !seen_devs.insert(meta.dev()) {
            continue;
        }
        let frsize = vfs.f_frsize as u64;
        let free = (vfs.f_bavail as u64).saturating_mul(frsize);
        let total = (vfs.f_blocks as u64).saturating_mul(frsize);
        out.push((p.clone(), (free, total)));
    }
    out
}
