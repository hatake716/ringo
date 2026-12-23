//! Spotify Soloist 公式再生バイナリの純 Rust ダウンローダー・展開・インストーラー。

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::Duration;

use flate2::read::GzDecoder;
use url::Url;

const DEFAULT_ARCHIVE_URL: &str =
    "https://soloist-builds.spotifycdn.com/soloist_release_x86_64.tar.gz";
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const MAX_LONG_NAME_BYTES: usize = 4096;
const MAX_PAX_BYTES: usize = 64 * 1024;

struct TempDirGuard(Option<PathBuf>);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn soloist_dir() -> PathBuf {
    let base = env::var("XDG_DATA_HOME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(home).join(".local").join("share")
        });
    base.join("cliamp-music").join("soloist")
}

fn resolve_soloist_wrapper() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("cliamp-music-soloist");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("cliamp-music-soloist")
}

fn acquire_flock(lock_path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    let _ = fs::set_permissions(lock_path, fs::Permissions::from_mode(0o600));
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

fn fetch_archive(archive_url: &str, archive_path: &Path) -> Result<(), String> {
    let parsed = Url::parse(archive_url.trim())
        .map_err(|e| format!("アーカイブ URL の解析に失敗 ({archive_url}): {e}"))?;

    match parsed.scheme() {
        "file" => {
            let src = parsed
                .to_file_path()
                .map_err(|_| format!("不正な file:// URL です: {archive_url}"))?;
            fs::copy(&src, archive_path)
                .map_err(|e| format!("ローカルアーカイブのコピーに失敗 ({}): {e}", src.display()))?;
            let _ = fs::set_permissions(archive_path, fs::Permissions::from_mode(0o600));
            Ok(())
        }
        "https" => fetch_https_archive(&parsed, archive_path),
        other => Err(format!(
            "許可されていない URL スキームです ({other}): https または file のみ対応しています"
        )),
    }
}

fn fetch_https_archive(initial_url: &Url, archive_path: &Path) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(180))
        .build();

    let mut last_err = String::new();
    for attempt in 0..=2 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(500 * attempt as u64));
        }
        match fetch_https_once(&agent, initial_url, archive_path) {
            Ok(()) => return Ok(()),
            Err(FetchAttemptError::Fatal(msg)) => return Err(msg),
            Err(FetchAttemptError::Retryable(msg)) => last_err = msg,
        }
    }
    Err(last_err)
}

enum FetchAttemptError {
    Retryable(String),
    Fatal(String),
}

fn fetch_https_once(
    agent: &ureq::Agent,
    initial_url: &Url,
    archive_path: &Path,
) -> Result<(), FetchAttemptError> {
    let mut current = initial_url.clone();
    for hop in 0..=MAX_REDIRECTS {
        if current.scheme() != "https" {
            return Err(FetchAttemptError::Fatal(format!(
                "HTTPS 以外へのリダイレクトは禁止されています: {current}"
            )));
        }
        let resp = match agent.get(current.as_str()).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => {
                let msg = format!("ダウンロードに失敗しました (HTTP {code})");
                if code >= 500 || code == 429 {
                    return Err(FetchAttemptError::Retryable(msg));
                }
                return Err(FetchAttemptError::Fatal(msg));
            }
            Err(ureq::Error::Transport(e)) => {
                return Err(FetchAttemptError::Retryable(format!(
                    "ダウンロード通信に失敗しました: {e}"
                )));
            }
        };

        let status = resp.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                return Err(FetchAttemptError::Fatal(
                    "リダイレクト回数が上限を超えました".to_string(),
                ));
            }
            let loc = resp.header("Location").ok_or_else(|| {
                FetchAttemptError::Fatal(format!("リダイレクト先 Location がありません (HTTP {status})"))
            })?;
            let next_url = current.join(loc).map_err(|e| {
                FetchAttemptError::Fatal(format!("リダイレクト先 URL の解析に失敗 ({loc}): {e}"))
            })?;
            if next_url.scheme() != "https" {
                return Err(FetchAttemptError::Fatal(format!(
                    "HTTPS 以外へのリダイレクトは禁止されています: {next_url}"
                )));
            }
            current = next_url;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(FetchAttemptError::Fatal(format!(
                "予期しない HTTP ステータスです ({status})"
            )));
        }

        let mut dest = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(archive_path)
            .map_err(|e| FetchAttemptError::Fatal(format!("一時ファイル作成失敗: {e}")))?;
        let _ = fs::set_permissions(archive_path, fs::Permissions::from_mode(0o600));

        let mut reader = resp.into_reader().take(MAX_ARCHIVE_BYTES + 1);
        let copied = io::copy(&mut reader, &mut dest)
            .map_err(|e| FetchAttemptError::Retryable(format!("ダウンロード受信中に失敗: {e}")))?;
        if copied > MAX_ARCHIVE_BYTES {
            let _ = fs::remove_file(archive_path);
            return Err(FetchAttemptError::Fatal(
                "アーカイブサイズが上限 (256 MiB) を超えています".to_string(),
            ));
        }
        dest.flush()
            .map_err(|e| FetchAttemptError::Fatal(format!("一時ファイル書き込み失敗: {e}")))?;
        return Ok(());
    }

    Err(FetchAttemptError::Fatal(
        "リダイレクト回数が上限を超えました".to_string(),
    ))
}

fn read_tar_block(r: &mut impl Read) -> Result<Option<[u8; 512]>, String> {
    let mut buf = [0u8; 512];
    let mut total = 0usize;
    while total < 512 {
        match r.read(&mut buf[total..]) {
            Ok(0) => {
                if total == 0 {
                    return Ok(None);
                }
                return Err("TAR ヘッダーの途中でファイルが終了しました".to_string());
            }
            Ok(n) => total += n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("TAR 読み取り失敗: {e}")),
        }
    }
    if buf.iter().all(|&b| b == 0) {
        return Ok(None);
    }
    Ok(Some(buf))
}

fn parse_c_str(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn parse_tar_octal(bytes: &[u8]) -> Result<u64, String> {
    let s = std::str::from_utf8(bytes)
        .map_err(|_| "TAR 数値フィールドが UTF-8 ではありません".to_string())?;
    let trimmed = s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8).map_err(|e| format!("TAR 8進数解析失敗 ({trimmed}): {e}"))
}

fn parse_tar_size(bytes: &[u8]) -> Result<u64, String> {
    if bytes.is_empty() {
        return Ok(0);
    }
    if (bytes[0] & 0x80) != 0 {
        if (bytes[0] & 0x40) != 0 {
            return Err("TAR の負のファイルサイズは非対応です".to_string());
        }
        let mut val = (bytes[0] & 0x3f) as u64;
        for &b in &bytes[1..] {
            val = val
                .checked_shl(8)
                .ok_or_else(|| "TAR base-256 サイズがオーバーフローしました".to_string())?
                | (b as u64);
        }
        return Ok(val);
    }
    parse_tar_octal(bytes)
}

fn verify_tar_checksum(hdr: &[u8; 512]) -> Result<(), String> {
    let stored = parse_tar_octal(&hdr[148..156])?;
    let computed: u64 = hdr
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                b' ' as u64
            } else {
                b as u64
            }
        })
        .sum();
    if stored != computed {
        return Err(format!(
            "TAR ヘッダーのチェックサムが一致しません (expected {stored}, got {computed})"
        ));
    }
    Ok(())
}

fn copy_exact_stream(r: &mut impl Read, size: u64, w: &mut impl Write) -> Result<(), String> {
    let mut limited = r.take(size);
    let copied = io::copy(&mut limited, w).map_err(|e| format!("TAR データ展開失敗: {e}"))?;
    if copied != size {
        return Err("TAR エントリの途中でアーカイブが終了しました".to_string());
    }
    Ok(())
}

fn skip_tar_padding(r: &mut impl Read, size: u64) -> Result<(), String> {
    let rem = (size % 512) as usize;
    if rem == 0 {
        return Ok(());
    }
    let pad = 512 - rem;
    let mut buf = [0u8; 512];
    r.read_exact(&mut buf[..pad])
        .map_err(|e| format!("TAR パディング読み飛ばし失敗: {e}"))
}

fn parse_pax_records(data: &[u8]) -> Result<(Option<String>, Option<u64>), String> {
    let mut path = None;
    let mut size = None;
    let mut pos = 0usize;
    while pos < data.len() {
        let Some(sp_rel) = data[pos..].iter().position(|&b| b == b' ') else {
            return Err("PAX ヘッダーに区切り空白がありません".to_string());
        };
        let len_str = std::str::from_utf8(&data[pos..pos + sp_rel])
            .map_err(|_| "PAX レコード長が UTF-8 ではありません".to_string())?;
        let rec_len: usize = len_str
            .parse()
            .map_err(|e| format!("PAX レコード長解析失敗 ({len_str}): {e}"))?;
        if rec_len == 0 || pos + rec_len > data.len() {
            return Err("PAX レコード長が範囲外です".to_string());
        }
        let rec = &data[pos + sp_rel + 1..pos + rec_len];
        let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
        if let Some(eq) = rec.iter().position(|&b| b == b'=') {
            let key = &rec[..eq];
            let val = &rec[eq + 1..];
            if key == b"path" {
                path = Some(String::from_utf8_lossy(val).into_owned());
            } else if key == b"size" {
                let s = std::str::from_utf8(val)
                    .map_err(|_| "PAX size が UTF-8 ではありません".to_string())?;
                let parsed: u64 = s
                    .trim()
                    .parse()
                    .map_err(|e| format!("PAX size 解析失敗 ({s}): {e}"))?;
                size = Some(parsed);
            }
        }
        pos += rec_len;
    }
    Ok((path, size))
}

fn normalize_tar_member_name(raw: &str) -> &str {
    let mut s = raw;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s
}

type ExtractedDocs = Vec<(&'static str, PathBuf)>;

fn extract_soloist_tar_gz(archive: &Path, stage: &Path) -> Result<(PathBuf, ExtractedDocs), String> {
    let file = File::open(archive).map_err(|e| format!("アーカイブを開けません: {e}"))?;
    let mut gz = GzDecoder::new(BufReader::new(file));

    let mut pending_long_name: Option<String> = None;
    let mut pending_pax_path: Option<String> = None;
    let mut pending_pax_size: Option<u64> = None;

    let mut staged_bin: Option<PathBuf> = None;
    let mut docs: ExtractedDocs = Vec::new();

    while let Some(hdr) = read_tar_block(&mut gz)? {
        verify_tar_checksum(&hdr)?;
        let header_size = parse_tar_size(&hdr[124..136])?;
        let typeflag = hdr[156];

        match typeflag {
            b'L' => {
                if header_size > MAX_LONG_NAME_BYTES as u64 {
                    return Err("GNU LongLink パスが上限を超えています".to_string());
                }
                let mut buf = Vec::with_capacity(header_size as usize);
                copy_exact_stream(&mut gz, header_size, &mut buf)?;
                skip_tar_padding(&mut gz, header_size)?;
                let text = String::from_utf8_lossy(&buf)
                    .trim_end_matches('\0')
                    .to_string();
                pending_long_name = Some(text);
            }
            b'x' => {
                if header_size > MAX_PAX_BYTES as u64 {
                    return Err("PAX 拡張ヘッダーが上限を超えています".to_string());
                }
                let mut buf = Vec::with_capacity(header_size as usize);
                copy_exact_stream(&mut gz, header_size, &mut buf)?;
                skip_tar_padding(&mut gz, header_size)?;
                let (pax_path, pax_size) = parse_pax_records(&buf)?;
                if pax_path.is_some() {
                    pending_pax_path = pax_path;
                }
                if pax_size.is_some() {
                    pending_pax_size = pax_size;
                }
            }
            b'0' | b'\0' => {
                let entry_size = pending_pax_size.take().unwrap_or(header_size);
                let pax_name = pending_pax_path.take();
                let gnu_name = pending_long_name.take();
                let full_name = if let Some(p) = pax_name {
                    p
                } else if let Some(p) = gnu_name {
                    p
                } else {
                    let name = parse_c_str(&hdr[0..100]);
                    let prefix = parse_c_str(&hdr[345..500]);
                    if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    }
                };
                let member = normalize_tar_member_name(&full_name);

                let target = match member {
                    "soloist" => Some(("soloist", true)),
                    "THIRD_PARTY_LICENSES.txt" => Some(("THIRD_PARTY_LICENSES.txt", false)),
                    "CHANGELOG.md" => Some(("CHANGELOG.md", false)),
                    _ => None,
                };

                if let Some((canonical, is_bin)) = target {
                    if entry_size == 0 {
                        return Err(format!("{canonical} が空です"));
                    }
                    if entry_size > MAX_ARCHIVE_BYTES {
                        return Err(format!("{canonical} のサイズが上限を超えています"));
                    }
                    let dest_path = stage.join(canonical);
                    let mut dest = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(&dest_path)
                        .map_err(|e| format!("{canonical} の書き込み先作成に失敗: {e}"))?;
                    copy_exact_stream(&mut gz, entry_size, &mut dest)?;
                    dest.flush()
                        .map_err(|e| format!("{canonical} の書き込みに失敗: {e}"))?;
                    let mode = if is_bin { 0o700 } else { 0o600 };
                    fs::set_permissions(&dest_path, fs::Permissions::from_mode(mode))
                        .map_err(|e| format!("{canonical} の権限設定に失敗: {e}"))?;
                    if is_bin {
                        staged_bin = Some(dest_path);
                    } else {
                        docs.push((canonical, dest_path));
                    }
                } else {
                    copy_exact_stream(&mut gz, entry_size, &mut io::sink())?;
                }
                skip_tar_padding(&mut gz, entry_size)?;
            }
            _ => {
                let entry_size = pending_pax_size.take().unwrap_or(header_size);
                pending_long_name = None;
                pending_pax_path = None;
                copy_exact_stream(&mut gz, entry_size, &mut io::sink())?;
                skip_tar_padding(&mut gz, entry_size)?;
            }
        }
    }

    let bin = staged_bin
        .ok_or_else(|| "アーカイブから soloist バイナリを展開できませんでした".to_string())?;
    Ok((bin, docs))
}

fn run_install() -> Result<(), String> {
    let dir = soloist_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("導入先の作成に失敗: {e}"))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("ディレクトリ権限設定に失敗: {e}"))?;

    let _lock = acquire_flock(&dir.join(".install.lock"))
        .map_err(|e| format!("排他ロック取得に失敗: {e}"))?;

    let archive_url = env::var("SOLOIST_ARCHIVE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ARCHIVE_URL.to_string());
    let stage = dir.join(format!(".update.{}", process::id()));
    fs::create_dir_all(&stage).map_err(|e| format!("一時ディレクトリの作成に失敗: {e}"))?;
    let _ = fs::set_permissions(&stage, fs::Permissions::from_mode(0o700));
    let mut guard = TempDirGuard(Some(stage.clone()));

    let archive_path = stage.join("archive.tar.gz");
    fetch_archive(&archive_url, &archive_path)?;

    let (staged_bin, docs) = extract_soloist_tar_gz(&archive_path, &stage)?;

    let wrapper = resolve_soloist_wrapper();
    for check_arg in ["--version", "setup-api-key"] {
        let mut cmd = Command::new(&wrapper);
        cmd.env("SOLOIST_BIN_OVERRIDE", &staged_bin);
        if check_arg == "--version" {
            cmd.arg("--version");
        } else {
            cmd.args(["setup-api-key", "--help"]);
        }
        let status = cmd
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| format!("検証コマンド ({check_arg}) の起動に失敗: {e}"))?;
        if !status.success() {
            return Err(format!("検証コマンド ({check_arg}) が失敗しました: {status}"));
        }
    }

    for (doc_name, doc_dest) in docs {
        let _ = fs::rename(&doc_dest, dir.join(doc_name));
    }
    fs::rename(&staged_bin, dir.join("soloist"))
        .map_err(|e| format!("最終配置に失敗: {e}"))?;
    guard.0 = Some(stage);
    Ok(())
}

fn main() {
    unsafe {
        libc::umask(0o077);
    }

    if let Err(err) = run_install() {
        eprintln!("cliamp-music-soloist-install: {err}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    fn make_tar_header(name: &str, size: usize, typeflag: u8) -> [u8; 512] {
        let mut hdr = [0u8; 512];
        let name_bytes = name.as_bytes();
        let n = name_bytes.len().min(100);
        hdr[..n].copy_from_slice(&name_bytes[..n]);
        hdr[100..108].copy_from_slice(b"0000755\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let sz = format!("{:011o}\0", size);
        hdr[124..136].copy_from_slice(sz.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = typeflag;
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u64 = hdr.iter().map(|&b| b as u64).sum();
        let chk = format!("{:06o}\0 ", sum);
        hdr[148..156].copy_from_slice(chk.as_bytes());
        hdr
    }

    fn write_tar_entry(out: &mut Vec<u8>, name: &str, data: &[u8], typeflag: u8) {
        let hdr = make_tar_header(name, data.len(), typeflag);
        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            out.resize(out.len() + (512 - rem), 0);
        }
    }

    #[test]
    fn extracts_soloist_and_docs_from_tar_gz_including_pax_headers() {
        let mut tar_bytes = Vec::new();
        // Unrelated file should be skipped cleanly.
        write_tar_entry(&mut tar_bytes, "README.md", b"ignore me", b'0');
        // PAX extended header for ./soloist.
        let body = " path=./soloist\n";
        let mut total_len = body.len() + 2;
        loop {
            let cand = format!("{total_len}{body}");
            if cand.len() == total_len {
                break;
            }
            total_len = cand.len();
        }
        let pax_payload = format!("{total_len}{body}");
        write_tar_entry(&mut tar_bytes, "PaxHeaders.0/soloist", pax_payload.as_bytes(), b'x');
        write_tar_entry(&mut tar_bytes, "ignored_name", b"#!/bin/sh\necho ok\n", b'0');
        // Normal USTAR entry for CHANGELOG.md.
        write_tar_entry(&mut tar_bytes, "CHANGELOG.md", b"# Changelog\nv1.4.0\n", b'0');
        // End of archive (two zero blocks).
        tar_bytes.resize(tar_bytes.len() + 1024, 0);

        let tmp = tempfile::tempdir().unwrap();
        let archive_path = tmp.path().join("test.tar.gz");
        let stage = tmp.path().join("stage");
        fs::create_dir_all(&stage).unwrap();

        {
            let f = File::create(&archive_path).unwrap();
            let mut enc = GzEncoder::new(f, Compression::fast());
            enc.write_all(&tar_bytes).unwrap();
            enc.finish().unwrap();
        }

        let (bin, docs) = extract_soloist_tar_gz(&archive_path, &stage).unwrap();
        assert_eq!(bin, stage.join("soloist"));
        assert_eq!(fs::read_to_string(&bin).unwrap(), "#!/bin/sh\necho ok\n");
        assert!(!stage.join("README.md").exists());
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].0, "CHANGELOG.md");
        assert_eq!(fs::read_to_string(&docs[0].1).unwrap(), "# Changelog\nv1.4.0\n");
    }

    #[test]
    fn rejects_non_https_url_and_empty_soloist_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out.tar.gz");
        let err = fetch_archive("http://example.com/soloist.tar.gz", &dest).unwrap_err();
        assert!(err.contains("https"), "unexpected error: {err}");

        let mut tar_bytes = Vec::new();
        write_tar_entry(&mut tar_bytes, "soloist", b"", b'0');
        tar_bytes.resize(tar_bytes.len() + 1024, 0);
        let archive_path = tmp.path().join("empty.tar.gz");
        let stage = tmp.path().join("stage");
        fs::create_dir_all(&stage).unwrap();
        {
            let f = File::create(&archive_path).unwrap();
            let mut enc = GzEncoder::new(f, Compression::fast());
            enc.write_all(&tar_bytes).unwrap();
            enc.finish().unwrap();
        }
        let err = extract_soloist_tar_gz(&archive_path, &stage).unwrap_err();
        assert!(err.contains("空です"), "unexpected error: {err}");
    }
}
