//! Streaming disk <-> NAR helpers that avoid loading store contents into in-memory
//! `BlobEngine` or `DirectoryService` stores.

use std::{
    collections::BTreeSet,
    ffi::{CString, OsStr},
    fs,
    io::{self, BufRead, BufWriter, Read, Write},
    os::fd::AsRawFd,
    os::unix::ffi::OsStrExt,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc as std_mpsc,
    },
};

use bytes::Bytes;
use nix_compat::{
    nar::{reader as sync_nar_reader, writer as nar_writer},
    nixhash::{CAHash, HashAlgo, NixHash, NixHashDigester, Sha256Digester},
};
use snix_castore::refscan::{ReferencePattern, ReferenceScanner};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, BufReader};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::StreamReader;

use crate::nar::NarIngestionError;

const IO_BUF_SIZE: usize = 256 * 1024;
const PIPE_BUF_SIZE: usize = 128 * 1024;
const ASYNC_SCAN_THRESHOLD: u64 = 256 * 1024;
const SCAN_CHANNEL_DEPTH: usize = 8;
const EXTRACT_CHANNEL_DEPTH: usize = 16;

/// POSIX user-execute bit (`S_IXUSR`), matching C++ Nix `PosixSourceAccessor::maybeLstat`.
pub const NIX_EXEC_BIT_MASK: u32 = 0o100;

/// Returns `true` if a POSIX file mode marks the file as Nix-executable (`S_IXUSR`).
#[inline]
pub const fn is_nix_executable(mode: u32) -> bool {
    (mode & NIX_EXEC_BIT_MASK) != 0
}

/// Filesystem hashing mode shared across CLI, store, and FOD verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsHashMode {
    Flat,
    Recursive,
    Git,
}

/// Optional extra hash to compute while streaming a disk tree to NAR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskExtraHash {
    None,
    /// Flat hashing for `nix store add-file` / `nix-store --add-fixed` (ignores exec bit).
    Flat(HashAlgo),
    /// Strict FOD flat hashing (rejects executable files and non-regular root nodes).
    FlatFod(HashAlgo),
    Recursive(HashAlgo),
    Git(HashAlgo),
}

/// Result of streaming a disk path through NAR serialization + reference scanning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskNarScanResult {
    pub nar_size: u64,
    pub nar_sha256: [u8; 32],
    pub refscan_needles: BTreeSet<u64>,
    pub extra_hash: Option<NixHash>,
}

struct NarHashingWriter {
    nar_sha256: Sha256Digester,
    extra_recursive: Option<NixHashDigester>,
    nar_size: u64,
}

impl NarHashingWriter {
    fn new(extra_recursive_algo: Option<HashAlgo>) -> Self {
        Self {
            nar_sha256: Sha256Digester::new(),
            extra_recursive: extra_recursive_algo.map(NixHashDigester::new),
            nar_size: 0,
        }
    }
}

impl Write for NarHashingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.nar_size += buf.len() as u64;
        self.nar_sha256.update(buf);
        if let Some(ref mut d) = self.extra_recursive {
            d.update(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct ScanState<'a> {
    scanner: &'a ReferenceScanner<String>,
    tail: Vec<u8>,
    bridge: Vec<u8>,
    overlap: usize,
    longest: usize,
}

impl<'a> ScanState<'a> {
    fn new(scanner: &'a ReferenceScanner<String>) -> Self {
        let longest = scanner.pattern().longest_candidate();
        let overlap = longest.saturating_sub(1);
        Self {
            scanner,
            tail: Vec::with_capacity(overlap),
            bridge: Vec::with_capacity(overlap.saturating_mul(2)),
            overlap,
            longest,
        }
    }

    fn scan_bytes(&mut self, chunk: &[u8]) {
        if self.longest == 0 || chunk.is_empty() || self.scanner.all_matched() {
            return;
        }
        if !self.tail.is_empty() {
            let prefix_len = chunk.len().min(self.overlap);
            self.bridge.clear();
            self.bridge.extend_from_slice(&self.tail);
            self.bridge.extend_from_slice(&chunk[..prefix_len]);
            self.scanner.scan(&self.bridge);
            if chunk.len() > self.overlap && !self.scanner.all_matched() {
                self.scanner.scan(chunk);
            }
        } else {
            self.scanner.scan(chunk);
        }

        if self.overlap == 0 || self.scanner.all_matched() {
            self.tail.clear();
        } else if chunk.len() >= self.overlap {
            self.tail.clear();
            self.tail
                .extend_from_slice(&chunk[chunk.len() - self.overlap..]);
        } else {
            let total = self.tail.len() + chunk.len();
            if total > self.overlap {
                let drop_n = total - self.overlap;
                self.tail.drain(..drop_n);
            }
            self.tail.extend_from_slice(chunk);
        }
    }

    fn scan_slice(&self, bytes: &[u8]) {
        if self.longest == 0 || bytes.is_empty() || self.scanner.all_matched() {
            return;
        }
        self.scanner.scan(bytes);
    }

    fn finish_file(&mut self) {
        self.tail.clear();
        self.bridge.clear();
    }
}

enum ScanMsg {
    Bytes(Vec<u8>),
    Chunk { buf: Vec<u8>, len: usize },
    FinishFile,
}

enum ScanSink<'a> {
    Inline(ScanState<'a>),
    Async {
        tx: std_mpsc::SyncSender<ScanMsg>,
        recycle_rx: std_mpsc::Receiver<Vec<u8>>,
        scanner: &'a ReferenceScanner<String>,
    },
}

impl<'a> ScanSink<'a> {
    #[inline]
    fn all_matched(&self) -> bool {
        match self {
            ScanSink::Inline(s) => s.scanner.all_matched(),
            ScanSink::Async { scanner, .. } => scanner.all_matched(),
        }
    }

    #[inline]
    fn scan_slice(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.all_matched() {
            return;
        }
        match self {
            ScanSink::Inline(s) => s.scan_slice(bytes),
            ScanSink::Async { tx, .. } => {
                let _ = tx.send(ScanMsg::FinishFile);
                let _ = tx.send(ScanMsg::Bytes(bytes.to_vec()));
                let _ = tx.send(ScanMsg::FinishFile);
            }
        }
    }

    #[inline]
    fn scan_chunk(&mut self, chunk: &[u8]) {
        if chunk.is_empty() || self.all_matched() {
            return;
        }
        match self {
            ScanSink::Inline(s) => s.scan_bytes(chunk),
            ScanSink::Async { tx, recycle_rx, .. } => {
                let mut buf = recycle_rx
                    .try_recv()
                    .unwrap_or_else(|_| Vec::with_capacity(chunk.len().max(IO_BUF_SIZE)));
                buf.clear();
                buf.extend_from_slice(chunk);
                let len = buf.len();
                let _ = tx.send(ScanMsg::Chunk { buf, len });
            }
        }
    }

    #[inline]
    fn finish_file(&mut self) {
        match self {
            ScanSink::Inline(s) => s.finish_file(),
            ScanSink::Async { tx, .. } => {
                let _ = tx.send(ScanMsg::FinishFile);
            }
        }
    }
}

fn epoch_timespecs() -> [libc::timespec; 2] {
    [
        libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        },
        libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        },
    ]
}

fn set_epoch_mtime_path(path: &Path) -> io::Result<()> {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return Ok(());
    };
    let times = epoch_timespecs();
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) {
            return Err(err);
        }
    }
    Ok(())
}

fn canonicalize_file_fd(file: &fs::File, executable: bool) -> io::Result<()> {
    let fd = file.as_raw_fd();
    unsafe {
        let _ = libc::fchmod(fd, 0o644);
    }
    let times = epoch_timespecs();
    let rc = unsafe { libc::futimens(fd, times.as_ptr()) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EOPNOTSUPP)) {
            return Err(err);
        }
    }
    let ro_mode = if executable { 0o555 } else { 0o444 };
    if unsafe { libc::fchmod(fd, ro_mode) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct DigesterWriter(NixHashDigester);

impl Write for DigesterWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Stream a filesystem path (file, symlink, or directory) in NAR format into `writer`.
pub fn write_fs_to_nar<W: Write>(path: &Path, mut writer: W) -> io::Result<()> {
    let mut bw = BufWriter::with_capacity(IO_BUF_SIZE, &mut writer);
    let mut io_buf = vec![0u8; IO_BUF_SIZE];
    let nar_node = nar_writer::open(&mut bw)?;
    write_fs_to_nar_node(
        path,
        nar_node,
        true,
        false,
        false,
        &mut None,
        &mut None,
        &mut io_buf,
    )?;
    bw.flush()?;
    Ok(())
}

/// Compute a Git object hash (`blob` or recursive `tree`) for `path` matching C++ Nix `--mode git`.
pub fn git_hash_path(path: &Path, algo: HashAlgo) -> io::Result<NixHash> {
    fn hash_object(algo: HashAlgo, kind: &str, size: u64, body: &[u8]) -> NixHash {
        let mut d = NixHashDigester::new(algo);
        d.update(format!("{kind} {size}\0").as_bytes());
        d.update(body);
        d.finalize()
    }

    fn hash_node(
        path: &Path,
        algo: HashAlgo,
        allow_parallel: bool,
        io_buf: &mut [u8],
    ) -> io::Result<(NixHash, bool)> {
        let meta = fs::symlink_metadata(path)?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            let target = fs::read_link(path)?;
            let bytes = target.as_os_str().as_bytes();
            return Ok((hash_object(algo, "blob", bytes.len() as u64, bytes), false));
        }
        if ft.is_file() {
            let size = meta.size();
            let mut d = NixHashDigester::new(algo);
            d.update(format!("blob {size}\0").as_bytes());
            let mut f = fs::File::open(path)?;
            let mut remaining = size;
            while remaining > 0 {
                let max_read = io_buf.len().min(remaining as usize);
                let n = f.read(&mut io_buf[..max_read])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("file '{}' truncated while reading", path.display()),
                    ));
                }
                d.update(&io_buf[..n]);
                remaining -= n as u64;
            }
            return Ok((d.finalize(), false));
        }
        if ft.is_dir() {
            struct RawChild {
                sort_key: Vec<u8>,
                mode: &'static str,
                name: Vec<u8>,
                path: PathBuf,
            }
            struct TreeItem {
                sort_key: Vec<u8>,
                mode: &'static str,
                name: Vec<u8>,
                digest: Vec<u8>,
            }
            let mut raw_children = Vec::new();
            for entry_res in fs::read_dir(path)? {
                let entry = entry_res?;
                let name = entry.file_name().as_bytes().to_vec();
                let child_path = entry.path();
                let child_meta = fs::symlink_metadata(&child_path)?;
                let child_ft = child_meta.file_type();
                let (mode, is_dir) = if child_ft.is_dir() {
                    ("40000", true)
                } else if child_ft.is_symlink() {
                    ("120000", false)
                } else if child_ft.is_file() {
                    if is_nix_executable(child_meta.permissions().mode()) {
                        ("100755", false)
                    } else {
                        ("100644", false)
                    }
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("unsupported file type at '{}'", child_path.display()),
                    ));
                };
                let mut sort_key = name.clone();
                if is_dir {
                    sort_key.push(b'/');
                }
                raw_children.push(RawChild {
                    sort_key,
                    mode,
                    name,
                    path: child_path,
                });
            }

            let mut items: Vec<TreeItem> = if allow_parallel && raw_children.len() >= 4 {
                let n_workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(1, 8)
                    .min(raw_children.len());
                let next_idx = AtomicUsize::new(0);
                let abort = AtomicBool::new(false);
                let first_err: Mutex<Option<io::Error>> = Mutex::new(None);
                let worker_items: Mutex<Vec<Vec<TreeItem>>> =
                    Mutex::new(Vec::with_capacity(n_workers));

                std::thread::scope(|s| {
                    for _ in 0..n_workers {
                        let raw_children = &raw_children;
                        let next_idx = &next_idx;
                        let abort = &abort;
                        let first_err = &first_err;
                        let worker_items = &worker_items;
                        s.spawn(move || {
                            let mut local_buf = vec![0u8; IO_BUF_SIZE];
                            let mut out = Vec::new();
                            loop {
                                if abort.load(Ordering::Relaxed) {
                                    break;
                                }
                                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                                let Some(child) = raw_children.get(idx) else {
                                    break;
                                };
                                match hash_node(&child.path, algo, false, &mut local_buf) {
                                    Ok((child_hash, _)) => {
                                        out.push(TreeItem {
                                            sort_key: child.sort_key.clone(),
                                            mode: child.mode,
                                            name: child.name.clone(),
                                            digest: child_hash.digest_as_bytes().to_vec(),
                                        });
                                    }
                                    Err(e) => {
                                        let mut guard = first_err.lock().unwrap();
                                        if guard.is_none() {
                                            *guard = Some(e);
                                        }
                                        abort.store(true, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            worker_items.lock().unwrap().push(out);
                        });
                    }
                });
                if let Some(err) = first_err.into_inner().unwrap() {
                    return Err(err);
                }
                let mut merged = Vec::with_capacity(raw_children.len());
                for chunk in worker_items.into_inner().unwrap() {
                    merged.extend(chunk);
                }
                merged
            } else {
                let mut out = Vec::with_capacity(raw_children.len());
                for child in raw_children {
                    let (child_hash, _) = hash_node(&child.path, algo, allow_parallel, io_buf)?;
                    out.push(TreeItem {
                        sort_key: child.sort_key,
                        mode: child.mode,
                        name: child.name,
                        digest: child_hash.digest_as_bytes().to_vec(),
                    });
                }
                out
            };

            items.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));
            let mut body = Vec::new();
            for item in items {
                body.extend_from_slice(item.mode.as_bytes());
                body.push(b' ');
                body.extend_from_slice(&item.name);
                body.push(0);
                body.extend_from_slice(&item.digest);
            }
            return Ok((hash_object(algo, "tree", body.len() as u64, &body), true));
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported file type at '{}'", path.display()),
        ))
    }

    let mut io_buf = vec![0u8; IO_BUF_SIZE];
    Ok(hash_node(path, algo, true, &mut io_buf)?.0)
}

const NAR_BATCH_FILES: usize = 128;
const PARALLEL_NAR_FILE_THRESHOLD: usize = 32;

enum NarManifestNode {
    Dir(Vec<(Vec<u8>, NarManifestNode)>),
    Symlink(Vec<u8>),
    File {
        path: PathBuf,
        size: u64,
        executable: bool,
    },
}

fn build_nar_manifest(path: &Path, allow_parallel: bool) -> io::Result<NarManifestNode> {
    let meta = fs::symlink_metadata(path)?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = fs::read_link(path)?;
        return Ok(NarManifestNode::Symlink(target.as_os_str().as_bytes().to_vec()));
    }
    if ft.is_file() {
        return Ok(NarManifestNode::File {
            path: path.to_path_buf(),
            size: meta.size(),
            executable: is_nix_executable(meta.permissions().mode()),
        });
    }
    if ft.is_dir() {
        let mut entries: Vec<(Vec<u8>, PathBuf)> = Vec::new();
        for entry_res in fs::read_dir(path)? {
            let entry = entry_res?;
            entries.push((entry.file_name().as_bytes().to_vec(), entry.path()));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        if allow_parallel && entries.len() >= 4 {
            let n_workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 8)
                .min(entries.len());
            let next_idx = AtomicUsize::new(0);
            let abort = AtomicBool::new(false);
            let first_err: Mutex<Option<io::Error>> = Mutex::new(None);
            let slots: Vec<Mutex<Option<NarManifestNode>>> =
                (0..entries.len()).map(|_| Mutex::new(None)).collect();

            std::thread::scope(|s| {
                for _ in 0..n_workers {
                    let entries = &entries;
                    let next_idx = &next_idx;
                    let abort = &abort;
                    let first_err = &first_err;
                    let slots = &slots;
                    s.spawn(move || {
                        loop {
                            if abort.load(Ordering::Relaxed) {
                                break;
                            }
                            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            let Some((_, child_path)) = entries.get(idx) else {
                                break;
                            };
                            match build_nar_manifest(child_path, false) {
                                Ok(node) => {
                                    *slots[idx].lock().unwrap() = Some(node);
                                }
                                Err(e) => {
                                    let mut guard = first_err.lock().unwrap();
                                    if guard.is_none() {
                                        *guard = Some(e);
                                    }
                                    abort.store(true, Ordering::Relaxed);
                                    return;
                                }
                            }
                        }
                    });
                }
            });
            if let Some(err) = first_err.into_inner().unwrap() {
                return Err(err);
            }
            let mut children = Vec::with_capacity(entries.len());
            for ((name, _), slot) in entries.into_iter().zip(slots.into_iter()) {
                children.push((name, slot.into_inner().unwrap().unwrap()));
            }
            return Ok(NarManifestNode::Dir(children));
        }

        let mut children = Vec::with_capacity(entries.len());
        for (name, child_path) in entries {
            children.push((name, build_nar_manifest(&child_path, allow_parallel)?));
        }
        return Ok(NarManifestNode::Dir(children));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("unsupported file type at '{}'", path.display()),
    ))
}

fn collect_manifest_small_files<'a>(
    node: &'a NarManifestNode,
    small_files: &mut Vec<(&'a Path, u64)>,
    regular_files: &mut usize,
) {
    match node {
        NarManifestNode::Dir(children) => {
            for (_, child) in children {
                collect_manifest_small_files(child, small_files, regular_files);
            }
        }
        NarManifestNode::Symlink(_) => {}
        NarManifestNode::File { path, size, .. } => {
            *regular_files += 1;
            if *size > 0 && *size <= IO_BUF_SIZE as u64 {
                small_files.push((path.as_path(), *size));
            }
        }
    }
}

fn read_exact_small_file(path: &Path, size: u64) -> io::Result<Vec<u8>> {
    let mut f = fs::File::open(path)?;
    let target = size as usize;
    let mut buf = vec![0u8; target];
    let mut pos = 0usize;
    while pos < target {
        let n = f.read(&mut buf[pos..])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("file '{}' truncated while reading", path.display()),
            ));
        }
        pos += n;
    }
    Ok(buf)
}

struct SmallFileBatchReader<'a> {
    files: &'a [(&'a Path, u64)],
    cursor: usize,
    batch_start: usize,
    batch: Vec<io::Result<Vec<u8>>>,
}

impl<'a> SmallFileBatchReader<'a> {
    fn new(files: &'a [(&'a Path, u64)]) -> Self {
        Self {
            files,
            cursor: 0,
            batch_start: 0,
            batch: Vec::new(),
        }
    }

    fn take_next(&mut self) -> io::Result<Vec<u8>> {
        let idx = self.cursor;
        self.cursor += 1;
        let rel = idx.wrapping_sub(self.batch_start);
        if rel >= self.batch.len() {
            self.batch.clear();
            self.batch_start = idx;
            let end = (idx + NAR_BATCH_FILES).min(self.files.len());
            let slice = &self.files[idx..end];
            if slice.len() >= 8 {
                let n_workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(1, 8)
                    .min(slice.len());
                let next_idx = AtomicUsize::new(0);
                let slots: Vec<Mutex<Option<io::Result<Vec<u8>>>>> =
                    (0..slice.len()).map(|_| Mutex::new(None)).collect();
                std::thread::scope(|s| {
                    for _ in 0..n_workers {
                        let next_idx = &next_idx;
                        let slots = &slots;
                        s.spawn(move || {
                            loop {
                                let i = next_idx.fetch_add(1, Ordering::Relaxed);
                                let Some(&(p, sz)) = slice.get(i) else {
                                    break;
                                };
                                let res = read_exact_small_file(p, sz);
                                *slots[i].lock().unwrap() = Some(res);
                            }
                        });
                    }
                });
                self.batch = slots
                    .into_iter()
                    .map(|m| m.into_inner().unwrap().unwrap())
                    .collect();
            } else {
                self.batch = slice
                    .iter()
                    .map(|&(p, sz)| read_exact_small_file(p, sz))
                    .collect();
            }
        }
        std::mem::replace(
            &mut self.batch[idx - self.batch_start],
            Err(io::Error::other("consumed")),
        )
    }
}

fn write_manifest_to_nar<W: Write>(
    node: &NarManifestNode,
    nar_node: nar_writer::Node<'_, W>,
    small_reader: &mut Option<SmallFileBatchReader<'_>>,
    io_buf: &mut [u8],
) -> io::Result<()> {
    match node {
        NarManifestNode::Symlink(target) => nar_node.symlink(target),
        NarManifestNode::File {
            path,
            size,
            executable,
        } => {
            if *size > 0
                && *size <= IO_BUF_SIZE as u64
                && let Some(sr) = small_reader.as_mut()
            {
                let data = sr.take_next()?;
                let (w, manual) = nar_node.file_manual_write(*executable, *size)?;
                w.write_all(&data)?;
                return manual.close(w);
            }
            let (w, manual) = nar_node.file_manual_write(*executable, *size)?;
            let mut f = fs::File::open(path)?;
            let mut remaining = *size;
            while remaining > 0 {
                let max_read = io_buf.len().min(remaining as usize);
                let n = f.read(&mut io_buf[..max_read])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("file '{}' truncated while reading", path.display()),
                    ));
                }
                w.write_all(&io_buf[..n])?;
                remaining -= n as u64;
            }
            manual.close(w)
        }
        NarManifestNode::Dir(children) => {
            let mut dir = nar_node.directory()?;
            for (name, child) in children {
                let child_node = dir.entry(name)?;
                write_manifest_to_nar(child, child_node, small_reader, io_buf)?;
            }
            dir.close()
        }
    }
}

/// Compute a Flat, Recursive (NAR), or Git hash of `path` using the single canonical implementation.
pub fn compute_fs_hash(path: &Path, mode: FsHashMode, algo: HashAlgo) -> io::Result<NixHash> {
    match mode {
        FsHashMode::Flat => {
            let mut f = fs::File::open(path)?;
            let mut d = NixHashDigester::new(algo);
            let mut buf = vec![0u8; IO_BUF_SIZE];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                d.update(&buf[..n]);
            }
            Ok(d.finalize())
        }
        FsHashMode::Recursive => {
            let mut dw = DigesterWriter(NixHashDigester::new(algo));
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_dir() {
                let manifest = build_nar_manifest(path, true)?;
                let mut small_files = Vec::new();
                let mut regular_files = 0usize;
                collect_manifest_small_files(&manifest, &mut small_files, &mut regular_files);
                let mut small_reader = (regular_files >= PARALLEL_NAR_FILE_THRESHOLD
                    && !small_files.is_empty())
                .then(|| SmallFileBatchReader::new(&small_files));
                let mut bw = BufWriter::with_capacity(IO_BUF_SIZE, &mut dw);
                let mut io_buf = vec![0u8; IO_BUF_SIZE];
                let nar_node = nar_writer::open(&mut bw)?;
                write_manifest_to_nar(&manifest, nar_node, &mut small_reader, &mut io_buf)?;
                bw.flush()?;
                drop(bw);
            } else {
                write_fs_to_nar(path, &mut dw)?;
            }
            Ok(dw.0.finalize())
        }
        FsHashMode::Git => git_hash_path(path, algo),
    }
}

/// Synchronously stream `path` on disk into NAR hashing + optional reference scanning (with a
/// prebuilt [`ReferencePattern`]) + optional extra FOD hash verification + optional in-place
/// metadata canonicalization (`0444`/`0555` + epoch mtime, leaving root dir `0755` for `rename()`).
pub fn scan_and_hash_path_with_pattern_sync(
    path: &Path,
    refscan_pattern: Option<&ReferencePattern<String>>,
    extra_hash: DiskExtraHash,
    canonicalize_in_place: bool,
) -> io::Result<DiskNarScanResult> {
    let extra_recursive_algo = match extra_hash {
        DiskExtraHash::Recursive(algo) if algo != HashAlgo::Sha256 => Some(algo),
        _ => None,
    };

    let (mut flat_digester, reject_executable_flat) = match extra_hash {
        DiskExtraHash::Flat(algo) => (Some(NixHashDigester::new(algo)), false),
        DiskExtraHash::FlatFod(algo) => (Some(NixHashDigester::new(algo)), true),
        _ => (None, false),
    };

    let scanner = refscan_pattern
        .filter(|p| !p.candidates().is_empty())
        .map(|p| ReferenceScanner::new(p.clone()));

    let use_async_scan = if scanner.is_some() {
        fs::symlink_metadata(path)
            .map(|m| m.is_dir() || m.size() >= ASYNC_SCAN_THRESHOLD)
            .unwrap_or(false)
    } else {
        false
    };

    let mut io_buf = vec![0u8; IO_BUF_SIZE];
    let mut hasher = NarHashingWriter::new(extra_recursive_algo);

    if use_async_scan {
        let scanner_ref = scanner.as_ref().expect("checked is_some");
        std::thread::scope(|scope| -> io::Result<()> {
            let (tx, rx) = std_mpsc::sync_channel::<ScanMsg>(SCAN_CHANNEL_DEPTH);
            let (recycle_tx, recycle_rx) = std_mpsc::sync_channel::<Vec<u8>>(SCAN_CHANNEL_DEPTH);

            let worker = scope.spawn(move || {
                let mut state = ScanState::new(scanner_ref);
                while let Ok(msg) = rx.recv() {
                    match msg {
                        ScanMsg::Bytes(b) => state.scan_slice(&b),
                        ScanMsg::Chunk { buf, len } => {
                            state.scan_bytes(&buf[..len]);
                            let _ = recycle_tx.try_send(buf);
                        }
                        ScanMsg::FinishFile => state.finish_file(),
                    }
                }
            });

            let mut scan_sink = Some(ScanSink::Async {
                tx,
                recycle_rx,
                scanner: scanner_ref,
            });
            let walk_res = {
                let mut bw = BufWriter::with_capacity(IO_BUF_SIZE, &mut hasher);
                let nar_node = nar_writer::open(&mut bw)?;
                let r = write_fs_to_nar_node(
                    path,
                    nar_node,
                    true,
                    reject_executable_flat,
                    canonicalize_in_place,
                    &mut scan_sink,
                    &mut flat_digester,
                    &mut io_buf,
                );
                if r.is_ok() {
                    bw.flush()?;
                }
                r
            };
            // Drop sender before joining worker to prevent deadlock.
            drop(scan_sink);
            let _ = worker.join();
            walk_res
        })?;
    } else {
        let mut scan_sink = scanner.as_ref().map(|s| ScanSink::Inline(ScanState::new(s)));
        let mut bw = BufWriter::with_capacity(IO_BUF_SIZE, &mut hasher);
        let nar_node = nar_writer::open(&mut bw)?;
        write_fs_to_nar_node(
            path,
            nar_node,
            true,
            reject_executable_flat,
            canonicalize_in_place,
            &mut scan_sink,
            &mut flat_digester,
            &mut io_buf,
        )?;
        bw.flush()?;
    }

    let nar_sha256: [u8; 32] = hasher.nar_sha256.finalize().into();
    let nar_size = hasher.nar_size;

    let extra_hash_val = match extra_hash {
        DiskExtraHash::None => None,
        DiskExtraHash::Flat(_) | DiskExtraHash::FlatFod(_) => {
            flat_digester.map(NixHashDigester::finalize)
        }
        DiskExtraHash::Recursive(HashAlgo::Sha256) => Some(NixHash::Sha256(nar_sha256)),
        DiskExtraHash::Recursive(_) => hasher.extra_recursive.map(NixHashDigester::finalize),
        DiskExtraHash::Git(algo) => Some(git_hash_path(path, algo)?),
    };

    let matched_needles = scanner
        .map(|s| {
            s.matches()
                .into_iter()
                .enumerate()
                .filter_map(|(idx, matched)| matched.then_some(idx as u64))
                .collect()
        })
        .unwrap_or_default();

    Ok(DiskNarScanResult {
        nar_size,
        nar_sha256,
        refscan_needles: matched_needles,
        extra_hash: extra_hash_val,
    })
}

/// Synchronously stream `path` on disk into NAR hashing + optional reference scanning + optional
/// extra FOD hash verification without materializing blobs into `BlobEngine`.
pub fn scan_and_hash_path_sync(
    path: &Path,
    refscan_needles: &[String],
    extra_hash: DiskExtraHash,
) -> io::Result<DiskNarScanResult> {
    let pattern =
        (!refscan_needles.is_empty()).then(|| ReferencePattern::new(refscan_needles.to_vec()));
    scan_and_hash_path_with_pattern_sync(path, pattern.as_ref(), extra_hash, false)
}

/// Async wrapper around [`scan_and_hash_path_with_pattern_sync`] executed on Tokio's blocking pool.
pub async fn scan_and_hash_path_with_pattern(
    path: PathBuf,
    refscan_pattern: Option<ReferencePattern<String>>,
    extra_hash: DiskExtraHash,
    canonicalize_in_place: bool,
) -> io::Result<DiskNarScanResult> {
    tokio::task::spawn_blocking(move || {
        scan_and_hash_path_with_pattern_sync(
            &path,
            refscan_pattern.as_ref(),
            extra_hash,
            canonicalize_in_place,
        )
    })
    .await
    .map_err(io::Error::other)?
}

/// Async wrapper around [`scan_and_hash_path_sync`] executed on Tokio's blocking pool.
pub async fn scan_and_hash_path(
    path: PathBuf,
    refscan_needles: Vec<String>,
    extra_hash: DiskExtraHash,
) -> io::Result<DiskNarScanResult> {
    let pattern = (!refscan_needles.is_empty()).then(|| ReferencePattern::new(refscan_needles));
    scan_and_hash_path_with_pattern(path, pattern, extra_hash, false).await
}

fn write_fs_to_nar_node<W: Write>(
    path: &Path,
    nar_node: nar_writer::Node<'_, W>,
    is_root: bool,
    reject_executable_flat: bool,
    canonicalize_in_place: bool,
    scan_sink: &mut Option<ScanSink<'_>>,
    flat_digester: &mut Option<NixHashDigester>,
    io_buf: &mut [u8],
) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let ft = meta.file_type();

    if ft.is_symlink() {
        if is_root && flat_digester.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixed-output derivation with flat outputHashMode produced a non-regular or executable output",
            ));
        }
        let target = fs::read_link(path)?;
        let target_bytes = target.as_os_str().as_bytes();
        if let Some(ss) = scan_sink.as_mut() {
            ss.scan_slice(target_bytes);
        }
        nar_node.symlink(target_bytes)?;
        if canonicalize_in_place {
            set_epoch_mtime_path(path)?;
        }
        return Ok(());
    }

    if ft.is_file() {
        let executable = is_nix_executable(meta.permissions().mode());
        if is_root && flat_digester.is_some() && reject_executable_flat && executable {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixed-output derivation with flat outputHashMode produced a non-regular or executable output",
            ));
        }
        let size = meta.size();
        let (writer, manual) = nar_node.file_manual_write(executable, size)?;
        let mut file = fs::File::open(path)?;
        let mut remaining = size;
        while remaining > 0 {
            let max_read = io_buf.len().min(remaining as usize);
            let n = file.read(&mut io_buf[..max_read])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("file '{}' truncated while reading", path.display()),
                ));
            }
            let chunk = &io_buf[..n];
            writer.write_all(chunk)?;
            if let Some(d) = flat_digester.as_mut() {
                d.update(chunk);
            }
            if let Some(ss) = scan_sink.as_mut() {
                ss.scan_chunk(chunk);
            }
            remaining -= n as u64;
        }
        if let Some(ss) = scan_sink.as_mut() {
            ss.finish_file();
        }
        if canonicalize_in_place {
            canonicalize_file_fd(&file, executable)?;
        }
        manual.close(writer)?;
        return Ok(());
    }

    if ft.is_dir() {
        if is_root && flat_digester.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixed-output derivation with flat outputHashMode produced a non-regular or executable output",
            ));
        }
        let mut entries: Vec<(Vec<u8>, PathBuf)> = Vec::new();
        for entry_res in fs::read_dir(path)? {
            let entry = entry_res?;
            let fname = entry.file_name();
            entries.push((fname.as_bytes().to_vec(), entry.path()));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut dir = nar_node.directory()?;
        for (name, child_path) in entries {
            if let Some(ss) = scan_sink.as_mut() {
                ss.scan_slice(&name);
            }
            let child_node = dir.entry(&name)?;
            write_fs_to_nar_node(
                &child_path,
                child_node,
                false,
                reject_executable_flat,
                canonicalize_in_place,
                scan_sink,
                flat_digester,
                io_buf,
            )?;
        }
        dir.close()?;
        if canonicalize_in_place {
            if is_root {
                // Keep root dir owner-writable so cross-parent rename() can update `..`.
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
                set_epoch_mtime_path(path)?;
            } else {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
                set_epoch_mtime_path(path)?;
                fs::set_permissions(path, fs::Permissions::from_mode(0o555))?;
            }
        }
        return Ok(());
    }

    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("unsupported file type at '{}'", path.display()),
    ))
}

/// Best-effort recursive removal making directories writable before removing children.
///
/// Never calls `set_permissions` on symlinks or files so external symlink targets are untouched.
fn remove_tree_best_effort(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_dir() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
        if let Ok(rd) = fs::read_dir(path) {
            for entry in rd.flatten() {
                remove_tree_best_effort(&entry.path());
            }
        }
        let _ = fs::remove_dir(path);
    } else {
        let _ = fs::remove_file(path);
    }
}

struct ChannelBufReader {
    rx: mpsc::Receiver<io::Result<Bytes>>,
    current: Bytes,
    pos: usize,
    eof: bool,
}

impl ChannelBufReader {
    fn new(rx: mpsc::Receiver<io::Result<Bytes>>) -> Self {
        Self {
            rx,
            current: Bytes::new(),
            pos: 0,
            eof: false,
        }
    }
}

impl Read for ChannelBufReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let avail = self.fill_buf()?;
        if avail.is_empty() {
            return Ok(0);
        }
        let n = avail.len().min(buf.len());
        buf[..n].copy_from_slice(&avail[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for ChannelBufReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.pos >= self.current.len() {
            if self.eof {
                return Ok(&[]);
            }
            match self.rx.blocking_recv() {
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.current = chunk;
                    self.pos = 0;
                }
                Some(Err(e)) => return Err(e),
                None => {
                    self.eof = true;
                    return Ok(&[]);
                }
            }
        }
        Ok(&self.current[self.pos..])
    }

    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.current.len());
    }
}

/// Stream a NAR archive directly onto `dest` on disk while computing its NAR SHA-256 and size
/// (plus optional CA hash verification), pipelining async read/hash into a single blocking
/// extractor thread with a shared 128 KiB buffer and zero `BlobEngine` allocation.
pub async fn extract_nar_to_disk_and_hash<R>(
    reader: &mut R,
    dest: &Path,
    expected_cahash: &Option<CAHash>,
) -> Result<([u8; 32], u64), NarIngestionError>
where
    R: AsyncRead + Unpin + Send,
{
    let extra_nar_algo = match expected_cahash {
        Some(CAHash::Nar(h)) if h.algo() != HashAlgo::Sha256 => Some(h.algo()),
        _ => None,
    };

    let flat_algo = match expected_cahash {
        Some(CAHash::Flat(h)) => Some(h.algo()),
        Some(CAHash::Text(_)) => Some(HashAlgo::Sha256),
        _ => None,
    };

    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(EXTRACT_CHANNEL_DEPTH);
    let dest_owned = dest.to_path_buf();
    let extract_handle = tokio::task::spawn_blocking(move || -> Result<Option<NixHashDigester>, NarIngestionError> {
        let mut flat_digester = flat_algo.map(NixHashDigester::new);
        let mut br = ChannelBufReader::new(rx);
        let mut reader_ref: &mut (dyn BufRead + Send) = &mut br;
        let mut io_buf = vec![0u8; PIPE_BUF_SIZE];
        let res = (|| -> Result<(), NarIngestionError> {
            let root_node = sync_nar_reader::open(&mut reader_ref).map_err(NarIngestionError::Io)?;
            extract_nar_node_sync(root_node, &dest_owned, true, &mut flat_digester, &mut io_buf)
        })();
        if let Err(err) = res {
            remove_tree_best_effort(&dest_owned);
            return Err(err);
        }
        Ok(flat_digester)
    });

    let mut nar_hash = Sha256Digester::new();
    let mut nar_size: u64 = 0;
    let mut extra_nar_digester = extra_nar_algo.map(NixHashDigester::new);
    let mut read_buf = vec![0u8; PIPE_BUF_SIZE];
    let mut read_err: Option<io::Error> = None;

    loop {
        match reader.read(&mut read_buf).await {
            Ok(0) => break,
            Ok(n) => {
                let slice = &read_buf[..n];
                nar_size += n as u64;
                nar_hash.update(slice);
                if let Some(ref mut d) = extra_nar_digester {
                    d.update(slice);
                }
                if tx.send(Ok(Bytes::copy_from_slice(slice))).await.is_err() {
                    break;
                }
            }
            Err(e) => {
                let _ = tx.send(Err(io::Error::new(e.kind(), e.to_string()))).await;
                read_err = Some(e);
                break;
            }
        }
    }
    drop(tx);

    let flat_digester = extract_handle.await.map_err(io::Error::other)??;
    if let Some(e) = read_err {
        remove_tree_best_effort(dest);
        return Err(NarIngestionError::Io(e));
    }

    let nar_sha256: [u8; 32] = nar_hash.finalize().into();

    match expected_cahash {
        Some(CAHash::Nar(expected)) => {
            let actual = match extra_nar_digester {
                Some(d) => d.finalize(),
                None => NixHash::Sha256(nar_sha256),
            };
            if actual != *expected {
                remove_tree_best_effort(dest);
                return Err(NarIngestionError::HashMismatch {
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        Some(CAHash::Flat(expected)) => {
            let Some(d) = flat_digester else {
                remove_tree_best_effort(dest);
                return Err(NarIngestionError::TypeMismatch);
            };
            let actual = d.finalize();
            if actual != *expected {
                remove_tree_best_effort(dest);
                return Err(NarIngestionError::HashMismatch {
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        Some(CAHash::Text(expected)) => {
            let Some(d) = flat_digester else {
                remove_tree_best_effort(dest);
                return Err(NarIngestionError::TypeMismatch);
            };
            let actual = d.finalize();
            let expected_hash = NixHash::Sha256(*expected);
            if actual != expected_hash {
                remove_tree_best_effort(dest);
                return Err(NarIngestionError::HashMismatch {
                    expected: expected_hash,
                    actual,
                });
            }
        }
        Some(CAHash::Git(expected)) => {
            let dest_owned = dest.to_path_buf();
            let algo = expected.algo();
            let actual = tokio::task::spawn_blocking(move || git_hash_path(&dest_owned, algo))
                .await
                .map_err(io::Error::other)??;
            if actual != *expected {
                remove_tree_best_effort(dest);
                return Err(NarIngestionError::HashMismatch {
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        None => {}
    }

    Ok((nar_sha256, nar_size))
}

fn extract_nar_node_sync(
    node: sync_nar_reader::Node<'_, '_>,
    dest: &Path,
    is_root: bool,
    flat_digester: &mut Option<NixHashDigester>,
    io_buf: &mut [u8],
) -> Result<(), NarIngestionError> {
    match node {
        sync_nar_reader::Node::Symlink { target } => {
            if is_root && flat_digester.is_some() {
                return Err(NarIngestionError::TypeMismatch);
            }
            let target_os = OsStr::from_bytes(&target);
            symlink(target_os, dest)?;
            Ok(())
        }
        sync_nar_reader::Node::File {
            executable,
            mut reader,
        } => {
            if is_root && flat_digester.is_some() && executable {
                return Err(NarIngestionError::TypeMismatch);
            }
            let mut file = fs::File::create(dest)?;
            loop {
                let n = reader.read(io_buf)?;
                if n == 0 {
                    break;
                }
                if is_root && let Some(d) = flat_digester.as_mut() {
                    d.update(&io_buf[..n]);
                }
                file.write_all(&io_buf[..n])?;
            }
            file.flush()?;
            let mode = if executable { 0o755 } else { 0o644 };
            let _ = unsafe { libc::fchmod(file.as_raw_fd(), mode) };
            Ok(())
        }
        sync_nar_reader::Node::Directory(mut dir_reader) => {
            if is_root && flat_digester.is_some() {
                return Err(NarIngestionError::TypeMismatch);
            }
            fs::create_dir_all(dest)?;
            while let Some(entry) = dir_reader.next()? {
                let child_dest = dest.join(OsStr::from_bytes(entry.name));
                extract_nar_node_sync(entry.node, &child_dest, false, flat_digester, io_buf)?;
            }
            Ok(())
        }
    }
}

struct ChannelNarWriter {
    tx: mpsc::Sender<io::Result<Bytes>>,
    buf: Vec<u8>,
}

impl ChannelNarWriter {
    fn new(tx: mpsc::Sender<io::Result<Bytes>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(IO_BUF_SIZE),
        }
    }

    fn flush_chunk(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(
            &mut self.buf,
            Vec::with_capacity(IO_BUF_SIZE),
        ));
        self.tx.blocking_send(Ok(chunk)).map_err(|_| {
            io::Error::new(io::ErrorKind::BrokenPipe, "nar stream receiver dropped")
        })
    }
}

impl Write for ChannelNarWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut rem = data;
        while !rem.is_empty() {
            let space = IO_BUF_SIZE.saturating_sub(self.buf.len());
            if space == 0 {
                self.flush_chunk()?;
                continue;
            }
            let take = rem.len().min(space);
            self.buf.extend_from_slice(&rem[..take]);
            rem = &rem[take..];
            if self.buf.len() >= IO_BUF_SIZE {
                self.flush_chunk()?;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_chunk()
    }
}

/// Stream a filesystem path directly as a NAR `AsyncBufRead` with bounded memory (~256 KiB).
pub fn stream_disk_path_as_nar(
    path: PathBuf,
) -> io::Result<Box<dyn AsyncBufRead + Unpin + Send>> {
    let _ = fs::symlink_metadata(&path)?;
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(4);

    tokio::task::spawn_blocking(move || {
        let mut writer = ChannelNarWriter::new(tx.clone());
        let mut io_buf = vec![0u8; IO_BUF_SIZE];
        let res = (|| -> io::Result<()> {
            let nar_node = nar_writer::open(&mut writer)?;
            write_fs_to_nar_node(
                &path,
                nar_node,
                true,
                false,
                false,
                &mut None,
                &mut None,
                &mut io_buf,
            )?;
            writer.flush()?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = tx.blocking_send(Err(e));
        }
    });

    let stream = ReceiverStream::new(rx);
    let reader = StreamReader::new(stream);
    Ok(Box::new(BufReader::with_capacity(IO_BUF_SIZE, reader)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_scan_and_hash_tree_and_refscan_cross_chunk_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pkg");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("share")).unwrap();

        let needle_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(); // 32 bytes
        let needle_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(); // 32 bytes
        let needle_unused = "cccccccccccccccccccccccccccccccc".to_string();

        // Place needle_a directly across the 64 KiB boundary!
        let mut file_bytes = vec![b'x'; IO_BUF_SIZE - 12];
        file_bytes.extend_from_slice(needle_a.as_bytes());
        file_bytes.extend_from_slice(b"tail");
        fs::write(root.join("bin/tool"), &file_bytes).unwrap();
        fs::set_permissions(root.join("bin/tool"), fs::Permissions::from_mode(0o755)).unwrap();

        // Symlink (including a broken target) carrying needle_b
        symlink(format!("/nix/store/{needle_b}-dep/lib"), root.join("share/link")).unwrap();

        let res = scan_and_hash_path(
            root.clone(),
            vec![needle_a.clone(), needle_b.clone(), needle_unused.clone()],
            DiskExtraHash::None,
        )
        .await
        .unwrap();

        assert_eq!(res.refscan_needles, BTreeSet::from([0, 1]));

        // Verify exact NAR parity with stream_disk_path_as_nar
        let mut reader = stream_disk_path_as_nar(root).unwrap();
        let mut streamed = Vec::new();
        reader.read_to_end(&mut streamed).await.unwrap();

        assert_eq!(streamed.len() as u64, res.nar_size);
        let expected_sha = HashAlgo::Sha256.digest_bytes(&streamed);
        assert_eq!(NixHash::Sha256(res.nar_sha256), expected_sha);
    }

    #[tokio::test]
    async fn test_scan_flat_and_recursive_fod_hashes() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("flat.txt");
        let payload = b"flat-fod-payload";
        fs::write(&f, payload).unwrap();

        let flat_res = scan_and_hash_path(
            f.clone(),
            vec![],
            DiskExtraHash::Flat(HashAlgo::Sha256),
        )
        .await
        .unwrap();
        assert_eq!(
            flat_res.extra_hash,
            Some(HashAlgo::Sha256.digest_bytes(payload))
        );

        let rec512 = scan_and_hash_path(
            f.clone(),
            vec![],
            DiskExtraHash::Recursive(HashAlgo::Sha512),
        )
        .await
        .unwrap();
        let mut nar = Vec::new();
        stream_disk_path_as_nar(f.clone())
            .unwrap()
            .read_to_end(&mut nar)
            .await
            .unwrap();
        assert_eq!(
            rec512.extra_hash,
            Some(HashAlgo::Sha512.digest_bytes(&nar))
        );

        // Executable regular file must be rejected in FlatFod mode, but allowed in Flat mode (add-file)
        fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
        let err = scan_and_hash_path(f.clone(), vec![], DiskExtraHash::FlatFod(HashAlgo::Sha256))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let add_file_flat = scan_and_hash_path(f, vec![], DiskExtraHash::Flat(HashAlgo::Sha256))
            .await
            .unwrap();
        assert_eq!(
            add_file_flat.extra_hash,
            Some(HashAlgo::Sha256.digest_bytes(payload))
        );
    }

    #[tokio::test]
    async fn test_extract_nar_to_disk_roundtrip_and_mismatch_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/run.sh"), b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(src.join("sub/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("sub/run.sh", src.join("latest")).unwrap();

        let mut nar_bytes = Vec::new();
        stream_disk_path_as_nar(src)
            .unwrap()
            .read_to_end(&mut nar_bytes)
            .await
            .unwrap();
        let NixHash::Sha256(nar_sha) = HashAlgo::Sha256.digest_bytes(&nar_bytes) else {
            unreachable!()
        };

        // Valid roundtrip
        let dst = tmp.path().join("dst");
        let (got_sha, got_size) = extract_nar_to_disk_and_hash(
            &mut std::io::Cursor::new(&nar_bytes),
            &dst,
            &Some(CAHash::Nar(NixHash::Sha256(nar_sha))),
        )
        .await
        .unwrap();
        assert_eq!(got_sha, nar_sha);
        assert_eq!(got_size, nar_bytes.len() as u64);
        assert_eq!(fs::read(dst.join("sub/run.sh")).unwrap(), b"#!/bin/sh\necho hi\n");
        assert_ne!(
            fs::metadata(dst.join("sub/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o100,
            0
        );
        assert_eq!(fs::read_link(dst.join("latest")).unwrap(), Path::new("sub/run.sh"));

        // Mismatch must fail and clean up dst_bad
        let dst_bad = tmp.path().join("dst_bad");
        let err = extract_nar_to_disk_and_hash(
            &mut std::io::Cursor::new(&nar_bytes),
            &dst_bad,
            &Some(CAHash::Nar(NixHash::Sha256([0x11; 32]))),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, NarIngestionError::HashMismatch { .. }));
        assert!(!dst_bad.exists());
    }

    #[test]
    fn test_remove_tree_best_effort_preserves_symlink_target_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let target_dir = tmp.path().join("target-dir");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("file"), b"x").unwrap();
        fs::set_permissions(&target_dir, fs::Permissions::from_mode(0o555)).unwrap();

        let scratch = tmp.path().join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        symlink(&target_dir, scratch.join("link")).unwrap();

        remove_tree_best_effort(&scratch);
        assert!(!scratch.exists());
        assert_eq!(
            fs::symlink_metadata(&target_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o555
        );
        let _ = fs::set_permissions(&target_dir, fs::Permissions::from_mode(0o755));
    }
}
