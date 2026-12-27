//! Streaming disk <-> NAR helpers that avoid loading store contents into in-memory
//! `BlobEngine` or `DirectoryService` stores.

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::{self, BufWriter, Read, Write},
    os::unix::ffi::OsStrExt,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
};

use bytes::Bytes;
use nix_compat::{
    nar::{reader::r#async as nar_reader, writer as nar_writer},
    nixhash::{CAHash, HashAlgo, NixHash, NixHashDigester, Sha256Digester},
};
use snix_castore::refscan::{ReferencePattern, ReferenceScanner};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::{InspectReader, StreamReader};

use crate::nar::NarIngestionError;

const IO_BUF_SIZE: usize = 64 * 1024;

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
    buf: Vec<u8>,
    overlap: usize,
    longest: usize,
}

impl<'a> ScanState<'a> {
    fn new(scanner: &'a ReferenceScanner<String>) -> Self {
        let longest = scanner.pattern().longest_candidate();
        let overlap = longest.saturating_sub(1);
        Self {
            scanner,
            buf: Vec::with_capacity(IO_BUF_SIZE + overlap),
            overlap,
            longest,
        }
    }

    fn scan_bytes(&mut self, chunk: &[u8]) {
        if self.longest == 0 || chunk.is_empty() {
            return;
        }
        self.buf.extend_from_slice(chunk);
        if self.buf.len() >= self.longest {
            self.scanner.scan(&self.buf);
            if self.overlap == 0 {
                self.buf.clear();
            } else if self.buf.len() > self.overlap {
                let keep_from = self.buf.len() - self.overlap;
                self.buf.copy_within(keep_from.., 0);
                self.buf.truncate(self.overlap);
            }
        }
    }

    fn finish_file(&mut self) {
        self.buf.clear();
    }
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
    write_fs_to_nar_node(path, nar_node, true, false, &mut None, &mut None, &mut io_buf)?;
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

    fn hash_node(path: &Path, algo: HashAlgo, io_buf: &mut [u8]) -> io::Result<(NixHash, bool)> {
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
            struct TreeItem {
                sort_key: Vec<u8>,
                mode: &'static str,
                name: Vec<u8>,
                digest: Vec<u8>,
            }
            let mut items = Vec::new();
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
                let (child_hash, _) = hash_node(&child_path, algo, io_buf)?;
                let mut sort_key = name.clone();
                if is_dir {
                    sort_key.push(b'/');
                }
                items.push(TreeItem {
                    sort_key,
                    mode,
                    name,
                    digest: child_hash.digest_as_bytes().to_vec(),
                });
            }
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
    Ok(hash_node(path, algo, &mut io_buf)?.0)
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
            write_fs_to_nar(path, &mut dw)?;
            Ok(dw.0.finalize())
        }
        FsHashMode::Git => git_hash_path(path, algo),
    }
}

/// Synchronously stream `path` on disk into NAR hashing + optional reference scanning + optional
/// extra FOD hash verification without materializing blobs into `BlobEngine`.
pub fn scan_and_hash_path_sync(
    path: &Path,
    refscan_needles: &[String],
    extra_hash: DiskExtraHash,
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

    let scanner = (!refscan_needles.is_empty())
        .then(|| ReferenceScanner::new(ReferencePattern::new(refscan_needles.to_vec())));
    let mut scan_state = scanner.as_ref().map(ScanState::new);
    let mut io_buf = vec![0u8; IO_BUF_SIZE];

    let mut hasher = NarHashingWriter::new(extra_recursive_algo);
    {
        let mut bw = BufWriter::with_capacity(IO_BUF_SIZE, &mut hasher);
        let nar_node = nar_writer::open(&mut bw)?;
        write_fs_to_nar_node(
            path,
            nar_node,
            true,
            reject_executable_flat,
            &mut scan_state,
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

/// Async wrapper around [`scan_and_hash_path_sync`] executed on Tokio's blocking pool.
pub async fn scan_and_hash_path(
    path: PathBuf,
    refscan_needles: Vec<String>,
    extra_hash: DiskExtraHash,
) -> io::Result<DiskNarScanResult> {
    tokio::task::spawn_blocking(move || scan_and_hash_path_sync(&path, &refscan_needles, extra_hash))
        .await
        .map_err(io::Error::other)?
}

fn write_fs_to_nar_node<W: Write>(
    path: &Path,
    nar_node: nar_writer::Node<'_, W>,
    is_root: bool,
    reject_executable_flat: bool,
    scan_state: &mut Option<ScanState<'_>>,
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
        if let Some(ss) = scan_state.as_mut() {
            ss.scanner.scan(target_bytes);
        }
        nar_node.symlink(target_bytes)?;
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
            if let Some(ss) = scan_state.as_mut() {
                ss.scan_bytes(chunk);
            }
            remaining -= n as u64;
        }
        if let Some(ss) = scan_state.as_mut() {
            ss.finish_file();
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
            if let Some(ss) = scan_state.as_mut() {
                ss.scanner.scan(&name);
            }
            let child_node = dir.entry(&name)?;
            write_fs_to_nar_node(
                &child_path,
                child_node,
                false,
                reject_executable_flat,
                scan_state,
                flat_digester,
                io_buf,
            )?;
        }
        dir.close()?;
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

/// Stream a NAR archive directly onto `dest` on disk while computing its NAR SHA-256 and size
/// (plus optional CA hash verification), without putting contents into `BlobEngine`.
pub async fn extract_nar_to_disk_and_hash<R>(
    reader: &mut R,
    dest: &Path,
    expected_cahash: &Option<CAHash>,
) -> Result<([u8; 32], u64), NarIngestionError>
where
    R: AsyncRead + Unpin + Send,
{
    let mut nar_hash = Sha256Digester::new();
    let mut nar_size: u64 = 0;

    let extra_nar_algo = match expected_cahash {
        Some(CAHash::Nar(h)) if h.algo() != HashAlgo::Sha256 => Some(h.algo()),
        _ => None,
    };
    let mut extra_nar_digester = extra_nar_algo.map(NixHashDigester::new);

    let mut flat_digester = match expected_cahash {
        Some(CAHash::Flat(h)) => Some(NixHashDigester::new(h.algo())),
        Some(CAHash::Text(_)) => Some(NixHashDigester::new(HashAlgo::Sha256)),
        _ => None,
    };

    let inspected = InspectReader::new(reader, |b| {
        nar_size += b.len() as u64;
        nar_hash.update(b);
        if let Some(ref mut d) = extra_nar_digester {
            d.update(b);
        }
    });
    let mut buf_reader = BufReader::with_capacity(IO_BUF_SIZE, inspected);

    let extract_res: Result<(), NarIngestionError> = async {
        let root_node = nar_reader::open(&mut buf_reader)
            .await
            .map_err(NarIngestionError::Io)?;
        extract_nar_node(root_node, dest, true, &mut flat_digester).await
    }
    .await;

    if let Err(err) = extract_res {
        remove_tree_best_effort(dest);
        return Err(err);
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

fn extract_nar_node<'a, 'r>(
    node: nar_reader::Node<'a, 'r>,
    dest: &'a Path,
    is_root: bool,
    flat_digester: &'a mut Option<NixHashDigester>,
) -> futures::future::BoxFuture<'a, Result<(), NarIngestionError>> {
    Box::pin(async move {
        match node {
            nar_reader::Node::Symlink { target } => {
                if is_root && flat_digester.is_some() {
                    return Err(NarIngestionError::TypeMismatch);
                }
                let target_os = OsStr::from_bytes(&target).to_os_string();
                let dest_owned = dest.to_path_buf();
                tokio::task::spawn_blocking(move || symlink(target_os, dest_owned))
                    .await
                    .map_err(io::Error::other)??;
                Ok(())
            }
            nar_reader::Node::File {
                executable,
                mut reader,
            } => {
                if is_root && flat_digester.is_some() && executable {
                    return Err(NarIngestionError::TypeMismatch);
                }
                let mut file = tokio::fs::File::create(dest).await?;
                let mut buf = vec![0u8; IO_BUF_SIZE];
                loop {
                    let n = reader.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    if is_root && let Some(d) = flat_digester.as_mut() {
                        d.update(&buf[..n]);
                    }
                    file.write_all(&buf[..n]).await?;
                }
                file.flush().await?;
                drop(file);
                let mode = if executable { 0o755 } else { 0o644 };
                tokio::fs::set_permissions(dest, fs::Permissions::from_mode(mode)).await?;
                Ok(())
            }
            nar_reader::Node::Directory(mut dir_reader) => {
                if is_root && flat_digester.is_some() {
                    return Err(NarIngestionError::TypeMismatch);
                }
                tokio::fs::create_dir_all(dest).await?;
                while let Some(entry) = dir_reader.next().await? {
                    let child_dest = dest.join(OsStr::from_bytes(entry.name));
                    extract_nar_node(entry.node, &child_dest, false, flat_digester).await?;
                }
                Ok(())
            }
        }
    })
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
