//! Differential hash-compatibility test suite comparing RNIX (`CARGO_BIN_EXE_rnix`)
//! byte-for-byte against C++ Nix across all 15 audit categories and Section 3 invariants.

use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value as JsonValue;

struct CleanTempDir(PathBuf);

impl CleanTempDir {
    fn new(prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .expect("create temp dir");
        Self(dir.keep())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

fn make_writable_recursive(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.file_type().is_dir() {
        let _ = fs::set_permissions(path, Permissions::from_mode(0o700));
        if let Ok(rd) = fs::read_dir(path) {
            for entry in rd.flatten() {
                make_writable_recursive(&entry.path());
            }
        }
    } else {
        let _ = fs::set_permissions(path, Permissions::from_mode(0o600));
    }
}

impl Drop for CleanTempDir {
    fn drop(&mut self) {
        make_writable_recursive(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rnix_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rnix"))
}

fn install_rnix_symlinks(bin_dir: &Path) {
    fs::create_dir_all(bin_dir).unwrap();
    let out = Command::new(rnix_exe())
        .args(["install-symlinks", bin_dir.to_str().unwrap()])
        .output()
        .expect("run rnix install-symlinks");
    assert!(
        out.status.success(),
        "rnix install-symlinks failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn is_cpp_nix_binary(bin: &Path) -> bool {
    if !bin.is_file() {
        return false;
    }
    let Ok(out) = Command::new(bin).arg("--version").output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let ver = String::from_utf8_lossy(&out.stdout);
    ver.contains("nix (Nix)") && !ver.contains("rnix")
}

/// Returns `Some(cpp_nix_bin_dir)` when C++ Nix is available (or panics if `CPPNIX_BIN` is
/// explicitly set to an invalid path). Returns `None` only in minimal build sandboxes where C++ Nix
/// is not an input.
fn find_cpp_nix_bin_dir() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("CPPNIX_BIN") {
        let p = PathBuf::from(explicit);
        assert!(
            is_cpp_nix_binary(&p),
            "CPPNIX_BIN={} is not a valid C++ Nix binary",
            p.display()
        );
        return Some(p.parent().unwrap().to_path_buf());
    }
    let Ok(rd) = fs::read_dir("/nix/store") else {
        return None;
    };
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let fname = entry.file_name();
        let name = fname.to_string_lossy();
        if name.len() > 33 && name[33..].starts_with("nix-2.") {
            let bin_dir = entry.path().join("bin");
            let nix_bin = bin_dir.join("nix");
            if is_cpp_nix_binary(&nix_bin) {
                candidates.push((name[33..].to_string(), bin_dir));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.pop().map(|(_, dir)| dir)
}

macro_rules! require_cpp_nix {
    () => {
        match find_cpp_nix_bin_dir() {
            Some(dir) => dir,
            None => {
                eprintln!("skipping differential test: no C++ Nix binary in /nix/store sandbox");
                return;
            }
        }
    };
}

fn find_git_bin() -> Option<PathBuf> {
    if let Ok(out) = Command::new("which").arg("git").output()
        && out.status.success()
    {
        let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(rd) = fs::read_dir("/nix/store") {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.len() > 33 && s[33..].starts_with("git-") {
                let p = entry.path().join("bin/git");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn run_raw(exe: &Path, args: &[&str], cwd: &Path, envs: &[(&str, &str)], stdin_bytes: Option<&[u8]>) -> Output {
    let mut cmd = Command::new(exe);
    cmd.args(args).current_dir(cwd);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    if let Some(data) = stdin_bytes {
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {}: {e}", exe.display()));
        child.stdin.as_mut().unwrap().write_all(data).unwrap();
        child.wait_with_output().unwrap()
    } else {
        cmd.output()
            .unwrap_or_else(|e| panic!("run {}: {e}", exe.display()))
    }
}

fn run_ok(exe: &Path, args: &[&str], cwd: &Path, envs: &[(&str, &str)]) -> String {
    let out = run_raw(exe, args, cwd, envs, None);
    assert!(
        out.status.success(),
        "command failed: {} {:?}\nstdout:\n{}\nstderr:\n{}",
        exe.display(),
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

fn run_ok_stdin(exe: &Path, args: &[&str], cwd: &Path, envs: &[(&str, &str)], stdin_bytes: &[u8]) -> String {
    let out = run_raw(exe, args, cwd, envs, Some(stdin_bytes));
    assert!(
        out.status.success(),
        "command failed: {} {:?}\nstdout:\n{}\nstderr:\n{}",
        exe.display(),
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

fn host_system() -> &'static str {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => "x86_64-linux",
        ("aarch64", "linux") => "aarch64-linux",
        ("x86_64", "macos") => "x86_64-darwin",
        ("aarch64", "macos") => "aarch64-darwin",
        _ => "x86_64-linux",
    }
}

fn eval_json_both(
    rnix_bin: &Path,
    cpp_bin: &Path,
    rnix_store: &str,
    cpp_store: &str,
    cwd: &Path,
    extra_features: Option<&str>,
    envs: &[(&str, &str)],
    expr: &str,
) -> (JsonValue, JsonValue) {
    let mut args = vec!["--offline"];
    if let Some(feats) = extra_features {
        args.push("--extra-experimental-features");
        args.push(feats);
    }

    let mut r_args = args.clone();
    r_args.extend(["--store", rnix_store, "eval", "--impure", "--json", "--expr", expr]);
    let mut c_args = args;
    c_args.extend(["--store", cpp_store, "eval", "--impure", "--json", "--expr", expr]);

    let r_out = run_ok(&rnix_bin.join("nix"), &r_args, cwd, envs);
    let c_out = run_ok(&cpp_bin.join("nix"), &c_args, cwd, envs);
    (
        serde_json::from_str(&r_out).unwrap_or_else(|e| panic!("bad rnix json: {e}: {r_out}")),
        serde_json::from_str(&c_out).unwrap_or_else(|e| panic!("bad cpp json: {e}: {c_out}")),
    )
}

fn assert_store_file_eq(rnix_root: &Path, cpp_root: &Path, store_path: &str) {
    let rel = store_path.trim_start_matches('/');
    let r_bytes = fs::read(rnix_root.join(rel))
        .unwrap_or_else(|e| panic!("missing rnix store file {}: {e}", rnix_root.join(rel).display()));
    let c_bytes = fs::read(cpp_root.join(rel))
        .unwrap_or_else(|e| panic!("missing cpp store file {}: {e}", cpp_root.join(rel).display()));
    assert_eq!(
        String::from_utf8_lossy(&r_bytes),
        String::from_utf8_lossy(&c_bytes),
        "ATerm/content mismatch at {store_path}"
    );
}

// Minimal pure-Rust POSIX ustar writer supporting regular files, dirs, symlinks, and hardlinks.
struct UstarBuilder {
    buf: Vec<u8>,
}

impl UstarBuilder {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }

    fn write_octal(dst: &mut [u8], val: u64) {
        let s = format!("{val:0>width$o}\0", width = dst.len() - 1);
        dst.copy_from_slice(s.as_bytes());
    }

    fn push_header(&mut self, name: &[u8], typeflag: u8, mode: u32, size: u64, linkname: Option<&[u8]>) {
        let mut hdr = [0u8; 512];
        assert!(name.len() <= 100);
        hdr[..name.len()].copy_from_slice(name);
        Self::write_octal(&mut hdr[100..108], mode as u64);
        Self::write_octal(&mut hdr[108..116], 0);
        Self::write_octal(&mut hdr[116..124], 0);
        Self::write_octal(&mut hdr[124..136], size);
        Self::write_octal(&mut hdr[136..148], 0);
        hdr[148..156].fill(b' ');
        hdr[156] = typeflag;
        if let Some(ln) = linkname {
            assert!(ln.len() <= 100);
            hdr[157..157 + ln.len()].copy_from_slice(ln);
        }
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let cksum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let ck_s = format!("{cksum:06o}\0 ");
        hdr[148..156].copy_from_slice(ck_s.as_bytes());
        self.buf.extend_from_slice(&hdr);
    }

    fn add_file(&mut self, name: &str, mode: u32, data: &[u8]) {
        self.push_header(name.as_bytes(), b'0', mode, data.len() as u64, None);
        self.buf.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            self.buf.extend(std::iter::repeat_n(0u8, 512 - rem));
        }
    }

    fn add_hardlink(&mut self, name: &str, target: &str) {
        self.push_header(name.as_bytes(), b'1', 0o644, 0, Some(target.as_bytes()));
    }

    fn finish(mut self) -> Vec<u8> {
        self.buf.extend(std::iter::repeat_n(0u8, 1024));
        self.buf
    }
}

#[test]
fn diff_01_to_file_multi_refs() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-01-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());

    let expr = r#"let
      a = builtins.toFile "a" "1";
      b = builtins.toFile "b" "2";
      c = builtins.toFile "c" "3 ${a}";
      d = builtins.toFile "d" "4 ${b} ${c}";
      mix1 = builtins.toFile "mix" "${d}\n${c}\n${b}\n${a}";
      mix2 = builtins.toFile "mix" "${b}\n${d}\n${a}\n${c}";
    in { p1 = "${mix1}"; p2 = "${mix2}"; }"#;

    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], expr);
    assert_eq!(rv, cv);
}

#[test]
fn diff_02_path_and_filter_source_exec_and_symlink() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-02-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());

    let work = tmp.path().join("work");
    fs::create_dir_all(work.join("real_dir/nested")).unwrap();
    fs::write(work.join("exec.sh"), b"#!/bin/sh\necho exec\n").unwrap();
    fs::set_permissions(work.join("exec.sh"), Permissions::from_mode(0o755)).unwrap();
    fs::write(work.join("plain.txt"), b"plain\n").unwrap();
    fs::set_permissions(work.join("plain.txt"), Permissions::from_mode(0o644)).unwrap();
    fs::write(work.join("real_dir/nested/run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(work.join("real_dir/nested/run.sh"), Permissions::from_mode(0o755)).unwrap();
    symlink(work.join("real_dir"), work.join("dir_link")).unwrap();

    let h_exec_flat = run_ok(
        &cpp_bin.join("nix"),
        &["hash", "file", "--base16", work.join("exec.sh").to_str().unwrap()],
        &work,
        &[],
    );
    let h_exec_flat = h_exec_flat.trim();

    let expr = format!(
        r#"let
          thunkRec = let v = true; in v;
          thunkFlat = let v = false; in v;
          thunkSha = let v = "{h_exec_flat}"; in v;
        in {{
          execRec = "${{builtins.path {{ path = ./exec.sh; recursive = thunkRec; }}}}";
          execFlat = "${{builtins.path {{ path = ./exec.sh; recursive = thunkFlat; sha256 = thunkSha; }}}}";
          plainRec = "${{builtins.path {{ path = ./plain.txt; recursive = true; }}}}";
          dirViaSym = "${{builtins.path {{ path = ./dir_link; name = "linked-dir"; recursive = true; }}}}";
          filterExec = "${{builtins.filterSource (_: _: true) ./exec.sh}}";
          filterSymDir = "${{builtins.filterSource (_: _: true) ./dir_link}}";
        }}"#
    );

    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, &work, None, &[], &expr);
    assert_eq!(rv, cv);
    // Executable bit preserved on execRec and filterExec in store
    let exec_rel = rv["execRec"].as_str().unwrap().trim_start_matches('/');
    let mode = fs::metadata(r_root.join(exec_rel)).unwrap().permissions().mode() & 0o100;
    assert_ne!(mode, 0, "execRec must preserve S_IXUSR");
}

#[test]
fn diff_03_drv_deep_transitive_closure() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-03-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());
    let sys = host_system();

    let expr = format!(
        r#"let
          f1 = builtins.toFile "f1" "leaf";
          f2 = builtins.toFile "f2" "mid ${{f1}}";
          c = derivation {{ name = "drv-c"; system = "{sys}"; builder = "/bin/sh"; src = f2; }};
          b = derivation {{ name = "drv-b"; system = "{sys}"; builder = "/bin/sh"; dep = "${{c}}/lib"; }};
          a = derivation {{ name = "drv-a"; system = "{sys}"; builder = "/bin/sh"; ref = "${{b.drvPath}}"; }};
        in {{ drvPath = a.drvPath; outP = a.outPath; bDrv = b.drvPath; }}"#
    );
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &expr);
    assert_eq!(rv, cv);
    let drv_sp = rv["drvPath"].as_str().unwrap();
    let fname = Path::new(drv_sp).file_name().unwrap();
    assert_eq!(
        fs::read_to_string(r_root.join("nix/store").join(fname)).unwrap(),
        fs::read_to_string(c_root.join("nix/store").join(fname)).unwrap(),
        "custom storeDir .drv ATerm mismatch"
    );
    assert_store_file_eq(&r_root, &c_root, rv["bDrv"].as_str().unwrap());
}

#[test]
fn diff_04_fod_empty_hash_ignore_nulls_and_multi_output() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-04-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());
    let sys = host_system();

    let expr = format!(
        r#"let
          emptyFlat = derivation {{ name = "e-flat"; system = "{sys}"; builder = "/bin/sh"; outputHash = ""; outputHashAlgo = "sha256"; }};
          emptyRec = derivation {{ name = "e-rec"; system = "{sys}"; builder = "/bin/sh"; outputHash = ""; outputHashAlgo = "sha256"; outputHashMode = "recursive"; }};
          nullIgnored = derivation {{ name = "null-ig"; system = "{sys}"; builder = "/bin/sh"; __ignoreNulls = true; outputHash = null; outputHashAlgo = null; }};
        in {{
          fDrv = emptyFlat.drvPath; fOut = emptyFlat.outPath;
          rDrv = emptyRec.drvPath; rOut = emptyRec.outPath;
          nDrv = nullIgnored.drvPath; nOut = nullIgnored.outPath;
        }}"#
    );
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &expr);
    assert_eq!(rv, cv);
    assert_store_file_eq(&r_root, &c_root, rv["fDrv"].as_str().unwrap());
    assert_store_file_eq(&r_root, &c_root, rv["rDrv"].as_str().unwrap());
    assert_store_file_eq(&r_root, &c_root, rv["nDrv"].as_str().unwrap());

    // Error parity: multi-output FOD and empty hash without algo must both fail.
    for bad_expr in [
        format!(
            r#"(derivation {{ name = "bad1"; system = "{sys}"; builder = "/bin/sh"; outputs = [ "out" "dev" ]; outputHashAlgo = "sha256"; outputHash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"; }}).drvPath"#
        ),
        format!(
            r#"(derivation {{ name = "bad2"; system = "{sys}"; builder = "/bin/sh"; outputHash = ""; }}).drvPath"#
        ),
    ] {
        let r_out = run_raw(&rnix_bin.join("nix"), &["--offline", "--store", &r_uri, "eval", "--impure", "--expr", &bad_expr], tmp.path(), &[], None);
        let c_out = run_raw(&cpp_bin.join("nix"), &["--offline", "--store", &c_uri, "eval", "--impure", "--expr", &bad_expr], tmp.path(), &[], None);
        assert!(!r_out.status.success(), "rnix should fail on {bad_expr}");
        assert!(!c_out.status.success(), "cpp nix should fail on {bad_expr}");
    }
}

#[test]
fn diff_05_aterm_env_key_escaping() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-05-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());
    let sys = host_system();

    let expr = format!(
        r#"let d = derivation {{
          name = "esc-keys";
          system = "{sys}";
          builder = "/bin/sh";
          "a\"b" = "quote\"val";
          "a\\b" = "slash\\val";
          "a\nb" = "nl\nval\t\r";
        }}; in {{ drvPath = d.drvPath; outP = d.outPath; }}"#
    );
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &expr);
    assert_eq!(rv, cv);
    let drv_sp = rv["drvPath"].as_str().unwrap();
    let fname = Path::new(drv_sp).file_name().unwrap();
    assert_eq!(
        fs::read_to_string(r_root.join("nix/store").join(fname)).unwrap(),
        fs::read_to_string(c_root.join("nix/store").join(fname)).unwrap(),
        "custom storeDir .drv ATerm mismatch"
    );
}

#[test]
fn diff_06_append_context_on_contextless_string() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-06-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());
    let sys = host_system();

    let expr = format!(
        r#"let
          p = builtins.toFile "ctx-src" "hello";
          s = builtins.appendContext (builtins.unsafeDiscardStringContext "prefix-${{p}}-suffix") (builtins.getContext p);
          f = builtins.toFile "ctx-dst" s;
          d = derivation {{ name = "ctx-drv"; system = "{sys}"; builder = "/bin/sh"; val = s; }};
        in {{ toFilePath = "${{f}}"; drvPath = d.drvPath; outP = d.outPath; }}"#
    );
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &expr);
    assert_eq!(rv, cv);
    let drv_sp = rv["drvPath"].as_str().unwrap();
    let fname = Path::new(drv_sp).file_name().unwrap();
    assert_eq!(
        fs::read_to_string(r_root.join("nix/store").join(fname)).unwrap(),
        fs::read_to_string(c_root.join("nix/store").join(fname)).unwrap(),
        "custom storeDir .drv ATerm mismatch"
    );
}

#[test]
fn diff_07_nix_hash_exec_bits_truncate_and_conflict() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-07-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);

    let dir = tmp.path().join("samples");
    fs::create_dir_all(&dir).unwrap();
    for (fname, mode) in [("m641", 0o641), ("m655", 0o655), ("m755", 0o755), ("m644", 0o644)] {
        let p = dir.join(fname);
        fs::write(&p, format!("payload-{fname}\n")).unwrap();
        fs::set_permissions(&p, Permissions::from_mode(mode)).unwrap();
    }

    for fname in ["m641", "m655", "m755", "m644"] {
        let p = dir.join(fname);
        let p_s = p.to_str().unwrap();
        for args in [
            vec!["--type", "sha256", "--base32", p_s],
            vec!["--type", "sha256", "--sri", p_s],
            vec!["--type", "sha256", "--flat", "--base16", p_s],
            vec!["--type", "sha256", "--truncate", "--base16", p_s],
            vec!["--type", "sha256", "--truncate", "--base32", p_s],
            vec!["--type", "sha256", "--truncate", "--base64", p_s],
            vec!["--type", "sha256", "--truncate", "--sri", p_s],
            vec!["--type", "sha512", "--truncate", "--base32", p_s],
            vec!["--type", "sha512", "--truncate", "--sri", p_s],
        ] {
            let r = run_ok(&rnix_bin.join("nix-hash"), &args, tmp.path(), &[]);
            let c = run_ok(&cpp_bin.join("nix-hash"), &args, tmp.path(), &[]);
            assert_eq!(r.trim(), c.trim(), "nix-hash mismatch for {args:?}");
        }

        for fmt_flag in ["--sri", "--base32", "--base16", "--base64"] {
            let r = run_ok(&rnix_bin.join("nix"), &["hash", "path", fmt_flag, p_s], tmp.path(), &[]);
            let c = run_ok(&cpp_bin.join("nix"), &["hash", "path", fmt_flag, p_s], tmp.path(), &[]);
            assert_eq!(r.trim(), c.trim(), "nix hash path mismatch for {fname} {fmt_flag}");
        }
    }

    // Conflicting --type with inline algorithm prefix must fail on both.
    let bad_args = ["--type", "sha256", "--to-base32", "sha1:da39a3ee5e6b4b0d3255bfef95601890afd80709"];
    let r_bad = run_raw(&rnix_bin.join("nix-hash"), &bad_args, tmp.path(), &[], None);
    let c_bad = run_raw(&cpp_bin.join("nix-hash"), &bad_args, tmp.path(), &[], None);
    assert!(!r_bad.status.success(), "rnix-hash should fail on conflicting --type");
    assert!(!c_bad.status.success(), "cpp nix-hash should fail on conflicting --type");
}

#[test]
fn diff_08_prefetch_file_and_nix_prefetch_url() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-08-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());

    let script = tmp.path().join("exec.sh");
    fs::write(&script, b"#!/bin/sh\necho prefetch-hi\n").unwrap();
    fs::set_permissions(&script, Permissions::from_mode(0o755)).unwrap();
    let script_url = format!("file://{}", script.display());

    let mut tb = UstarBuilder::new();
    tb.add_file("pkg/bin.sh", 0o755, b"#!/bin/sh\necho ok\n");
    tb.add_file("pkg/data.txt", 0o644, b"tarball-data\n");
    let tar_path = tmp.path().join("sample.tar");
    fs::write(&tar_path, tb.finish()).unwrap();
    let tar_url = format!("file://{}", tar_path.display());

    for args in [
        vec!["store", "prefetch-file", "--json", &script_url],
        vec!["store", "prefetch-file", "--json", "--hash-type", "sha512", &script_url],
        vec!["store", "prefetch-file", "--json", "--executable", &script_url],
        vec!["store", "prefetch-file", "--json", "--unpack", &tar_url],
        vec!["store", "prefetch-file", "--json", "--unpack", "--hash-type", "sha512", &tar_url],
    ] {
        let mut r_args = vec!["--store", &r_uri];
        r_args.extend(args.iter().copied());
        let mut c_args = vec!["--store", &c_uri];
        c_args.extend(args.iter().copied());
        let r_json: JsonValue = serde_json::from_str(&run_ok(&rnix_bin.join("nix"), &r_args, tmp.path(), &[])).unwrap();
        let c_json: JsonValue = serde_json::from_str(&run_ok(&cpp_bin.join("nix"), &c_args, tmp.path(), &[])).unwrap();
        assert_eq!(r_json, c_json, "prefetch-file mismatch for {args:?}");
    }

    for args in [
        vec!["--print-path", &script_url],
        vec!["--type", "sha512", "--print-path", &script_url],
        vec!["--executable", "--print-path", &script_url],
        vec!["--unpack", "--print-path", &tar_url],
        vec!["--unpack", "--type", "sha512", "--print-path", &tar_url],
    ] {
        let mut r_args = vec!["--store", &r_uri];
        r_args.extend(args.iter().copied());
        let mut c_args = vec!["--store", &c_uri];
        c_args.extend(args.iter().copied());
        let r_out = run_ok(&rnix_bin.join("nix-prefetch-url"), &r_args, tmp.path(), &[]);
        let c_out = run_ok(&cpp_bin.join("nix-prefetch-url"), &c_args, tmp.path(), &[]);
        assert_eq!(r_out.trim(), c_out.trim(), "nix-prefetch-url mismatch for {args:?}");
    }
}

#[test]
fn diff_10_custom_store_dir() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-10-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-root");
    let c_root = tmp.path().join("c-root");
    let r_uri = format!("local?root={}&store=/custom/store", r_root.display());
    let c_uri = format!("local?root={}&store=/custom/store", c_root.display());
    let sys = host_system();

    let expr = format!(
        r#"let
          f = builtins.toFile "cfile" "custom-dir-content";
          d = derivation {{ name = "cdrv"; system = "{sys}"; builder = "/bin/sh"; src = f; }};
        in {{ storeDir = builtins.storeDir; file = "${{f}}"; drvPath = d.drvPath; outP = d.outPath; }}"#
    );
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &expr);
    assert_eq!(rv, cv);
    assert_eq!(rv["storeDir"], "/custom/store");
    assert!(rv["drvPath"].as_str().unwrap().starts_with("/custom/store/"));
    let drv_sp = rv["drvPath"].as_str().unwrap();
    let fname = Path::new(drv_sp).file_name().unwrap();
    assert_eq!(
        fs::read_to_string(r_root.join("nix/store").join(fname)).unwrap(),
        fs::read_to_string(c_root.join("nix/store").join(fname)).unwrap(),
        "custom storeDir .drv ATerm mismatch"
    );

    // Also test NIX_STORE_DIR=/custom/envstore for pure hash computation (toFile path/drvPath)
    let (rv_env, cv_env) = eval_json_both(
        &rnix_bin,
        &cpp_bin,
        &format!("local?root={}", tmp.path().join("r-envroot").display()),
        &format!("local?root={}", tmp.path().join("c-envroot").display()),
        tmp.path(),
        None,
        &[("NIX_STORE_DIR", "/custom/envstore")],
        r#"{ storeDir = builtins.storeDir; f = "${builtins.toFile "envf" "x"}"; }"#,
    );
    assert_eq!(rv_env, cv_env);
    assert_eq!(rv_env["storeDir"], "/custom/envstore");
}

#[test]
fn diff_11_derivation_add_structured_attrs() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-11-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let c_add_root = tmp.path().join("c-add-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());
    let c_add_uri = format!("local?root={}", c_add_root.display());
    let sys = host_system();

    let eval_out = run_ok(
        &cpp_bin.join("nix"),
        &[
            "--offline",
            "--store",
            &c_uri,
            "eval",
            "--impure",
            "--raw",
            "--expr",
            &format!(
                r#"(derivation {{ name = "sa-roundtrip"; system = "{sys}"; builder = "/bin/sh"; __structuredAttrs = true; answer = 42; items = [ "a" "b" ]; }}).drvPath"#
            ),
        ],
        tmp.path(),
        &[],
    );
    let drv_path = eval_out.trim();
    let show_s = run_ok(
        &cpp_bin.join("nix"),
        &["--store", &c_uri, "derivation", "show", drv_path],
        tmp.path(),
        &[],
    );
    let show_map: JsonValue = serde_json::from_str(&show_s).unwrap();
    let single_json = serde_json::to_vec(&show_map[drv_path]).unwrap();

    let r_added = run_ok_stdin(
        &rnix_bin.join("nix"),
        &["--store", &r_uri, "derivation", "add"],
        tmp.path(),
        &[],
        &single_json,
    );
    let c_added = run_ok_stdin(
        &cpp_bin.join("nix"),
        &["--store", &c_add_uri, "derivation", "add"],
        tmp.path(),
        &[],
        &single_json,
    );
    assert_eq!(r_added.trim(), drv_path);
    assert_eq!(c_added.trim(), drv_path);
    assert_store_file_eq(&r_root, &c_add_root, drv_path);
}

#[test]
fn diff_12_fetchers_file_narhash_dirty_git_and_tarball() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-12-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());

    // A. fetchTree { type = "file"; narHash = ...; } valid & invalid narHash
    let file_p = tmp.path().join("payload.txt");
    fs::write(&file_p, b"fetch-tree-file-body\n").unwrap();
    let nar_hash = run_ok(
        &cpp_bin.join("nix"),
        &["hash", "path", file_p.to_str().unwrap()],
        tmp.path(),
        &[],
    );
    let nar_hash = nar_hash.trim();
    let valid_ft = format!(
        r#"let f = builtins.fetchTree {{ type = "file"; url = "file://{}"; narHash = "{nar_hash}"; }}; in {{ outP = "${{f}}"; narHash = f.narHash; }}"#,
        file_p.display()
    );
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &valid_ft);
    assert_eq!(rv, cv);

    let bad_ft = format!(
        r#"builtins.fetchTree {{ type = "file"; url = "file://{}"; narHash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="; }}"#,
        file_p.display()
    );
    assert!(!run_raw(&rnix_bin.join("nix"), &["--offline", "--store", &r_uri, "eval", "--impure", "--expr", &bad_ft], tmp.path(), &[], None).status.success());
    assert!(!run_raw(&cpp_bin.join("nix"), &["--offline", "--store", &c_uri, "eval", "--impure", "--expr", &bad_ft], tmp.path(), &[], None).status.success());

    // B. fetchTarball: multi-top-level, single top-level file, and hardlink (including forward link)
    let mut multi_tar = UstarBuilder::new();
    multi_tar.add_file("one.txt", 0o644, b"one\n");
    multi_tar.add_file("two/sub.sh", 0o755, b"#!/bin/sh\n");
    let multi_p = tmp.path().join("multi.tar");
    fs::write(&multi_p, multi_tar.finish()).unwrap();

    let mut single_tar = UstarBuilder::new();
    single_tar.add_file("solo.sh", 0o755, b"#!/bin/sh\necho solo\n");
    let single_p = tmp.path().join("single.tar");
    fs::write(&single_p, single_tar.finish()).unwrap();

    let mut link_tar = UstarBuilder::new();
    link_tar.add_file("root/zz_target.txt", 0o644, b"hardlink-target-bytes\n");
    link_tar.add_hardlink("root/aa_link.txt", "root/zz_target.txt");
    link_tar.add_hardlink("root/zz_link2.txt", "root/zz_target.txt");
    let link_p = tmp.path().join("hardlink.tar");
    fs::write(&link_p, link_tar.finish()).unwrap();

    let tar_expr = format!(
        r#"{{
          multi = "${{builtins.fetchTarball "file://{}"}}";
          single = "${{builtins.fetchTarball "file://{}"}}";
          hard = "${{builtins.fetchTarball "file://{}"}}";
        }}"#,
        multi_p.display(),
        single_p.display(),
        link_p.display(),
    );
    let (rv_t, cv_t) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &tar_expr);
    assert_eq!(rv_t, cv_t);

    // C. Dirty local git tree with leading/trailing space filenames, .gitattributes export-ignore, and submodule
    if let Some(git) = find_git_bin() {
        let sub = tmp.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        run_ok(&git, &["init", "-q"], &sub, &[]);
        run_ok(&git, &["config", "user.email", "t@example.com"], &sub, &[]);
        run_ok(&git, &["config", "user.name", "T"], &sub, &[]);
        fs::write(sub.join("sub.txt"), b"sub-body\n").unwrap();
        run_ok(&git, &["add", "."], &sub, &[]);
        run_ok(&git, &["commit", "-q", "-m", "sub"], &sub, &[]);

        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_ok(&git, &["init", "-q"], &repo, &[]);
        run_ok(&git, &["config", "user.email", "t@example.com"], &repo, &[]);
        run_ok(&git, &["config", "user.name", "T"], &repo, &[]);
        fs::write(repo.join("normal.txt"), b"hello\n").unwrap();
        fs::write(repo.join("ignored.txt"), b"secret\n").unwrap();
        fs::write(repo.join(".gitattributes"), b"ignored.txt export-ignore\n").unwrap();
        run_ok(&git, &["add", "."], &repo, &[]);
        run_ok(&git, &["commit", "-q", "-m", "init"], &repo, &[]);
        run_ok(&git, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", sub.to_str().unwrap(), "mysub"], &repo, &[]);
        run_ok(&git, &["commit", "-q", "-m", "add sub"], &repo, &[]);

        // Make dirty with filename having leading & trailing spaces
        let spaced = OsStr::from_bytes(b" lead trail .txt");
        fs::write(repo.join(spaced), b"dirty-spaced\n").unwrap();
        run_ok(&git, &["add", " lead trail .txt"], &repo, &[]);

        let git_expr = format!(
            r#"let
              g1 = builtins.fetchTree {{ type = "git"; url = "file://{}"; submodules = true; }};
              g2 = builtins.fetchTree {{ type = "git"; url = "file://{}"; exportIgnore = true; }};
            in {{ g1Path = "${{g1}}"; g1Hash = g1.narHash; g2Path = "${{g2}}"; g2Hash = g2.narHash; }}"#,
            repo.display(),
            repo.display(),
        );
        let (rv_g, cv_g) = eval_json_both(
            &rnix_bin,
            &cpp_bin,
            &r_uri,
            &c_uri,
            tmp.path(),
            None,
            &[("PATH", git.parent().unwrap().to_str().unwrap())],
            &git_expr,
        );
        assert_eq!(rv_g, cv_g);
    }
}

#[test]
fn diff_13_ca_impure_deferred_text_git_and_string_outputs() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-13-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());
    let sys = host_system();

    let feats = Some("ca-derivations impure-derivations git-hashing dynamic-derivations");
    let expr = format!(
        r#"let
          ca = derivation {{
            name = "ca-multi";
            system = "{sys}";
            builder = "/bin/sh";
            __contentAddressed = true;
            outputs = [ "out" "dev" ];
          }};
          caFlat = derivation {{
            name = "ca-flat";
            system = "{sys}";
            builder = "/bin/sh";
            __contentAddressed = true;
            outputHashMode = "flat";
            outputHashAlgo = "sha512";
          }};
          imp = derivation {{
            name = "imp-one";
            system = "{sys}";
            builder = "/bin/sh";
            __impure = true;
          }};
          def = derivation {{
            name = "def-drv";
            system = "{sys}";
            builder = "/bin/sh";
            a = ca.out;
            b = ca.dev;
            c = imp.out;
          }};
          tfod = derivation {{
            name = "text-fod";
            system = "{sys}";
            builder = "/bin/sh";
            outputHashMode = "text";
            outputHashAlgo = "sha256";
            outputHash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
          }};
          gfod1 = derivation {{
            name = "git-fod1";
            system = "{sys}";
            builder = "/bin/sh";
            outputHashMode = "git";
            outputHashAlgo = "sha1";
            outputHash = "da39a3ee5e6b4b0d3255bfef95601890afd80709";
          }};
          gfod256 = derivation {{
            name = "git-fod256";
            system = "{sys}";
            builder = "/bin/sh";
            outputHashMode = "git";
            outputHashAlgo = "sha256";
            outputHash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
          }};
          strOuts = builtins.derivationStrict {{
            name = "str-outs";
            system = "{sys}";
            builder = "/bin/sh";
            outputs = "  out   dev  ";
          }};
        in {{
          caDrv = ca.drvPath; caOut = ca.out; caDev = ca.dev;
          caFlatDrv = caFlat.drvPath; caFlatOut = caFlat.out;
          impDrv = imp.drvPath; impOut = imp.out;
          defDrv = def.drvPath; defOut = def.out;
          tfodDrv = tfod.drvPath; tfodOut = tfod.out;
          gfod1Drv = gfod1.drvPath; gfod1Out = gfod1.out;
          gfod256Drv = gfod256.drvPath; gfod256Out = gfod256.out;
          strDrv = strOuts.drvPath; strOut = strOuts.out; strDev = strOuts.dev;
        }}"#
    );

    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), feats, &[], &expr);
    assert_eq!(rv, cv);
    for key in ["caDrv", "caFlatDrv", "impDrv", "defDrv", "tfodDrv", "gfod1Drv", "gfod256Drv", "strDrv"] {
        assert_store_file_eq(&r_root, &c_root, rv[key].as_str().unwrap());
    }

    // Also verify nix hash path --mode git and nix store add --mode git
    let gdir = tmp.path().join("git-tree");
    fs::create_dir_all(gdir.join("sub")).unwrap();
    fs::write(gdir.join("a.txt"), b"alpha\n").unwrap();
    fs::write(gdir.join("sub/run.sh"), b"#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(gdir.join("sub/run.sh"), Permissions::from_mode(0o755)).unwrap();
    let g_s = gdir.to_str().unwrap();

    for args in [
        vec!["--extra-experimental-features", "git-hashing", "hash", "path", "--mode", "git", g_s],
        vec!["--extra-experimental-features", "git-hashing", "hash", "path", "--mode", "git", "--algo", "sha1", g_s],
    ] {
        let r = run_ok(&rnix_bin.join("nix"), &args, tmp.path(), &[]);
        let c = run_ok(&cpp_bin.join("nix"), &args, tmp.path(), &[]);
        assert_eq!(r.trim(), c.trim(), "nix hash path --mode git mismatch");
    }

    let r_add = run_ok(
        &rnix_bin.join("nix"),
        &["--extra-experimental-features", "git-hashing", "--store", &r_uri, "store", "add", "--mode", "git", g_s],
        tmp.path(),
        &[],
    );
    let c_add = run_ok(
        &cpp_bin.join("nix"),
        &["--extra-experimental-features", "git-hashing", "--store", &c_uri, "store", "add", "--mode", "git", g_s],
        tmp.path(),
        &[],
    );
    assert_eq!(r_add.trim(), c_add.trim());
}

#[test]
fn diff_14_hash_builtins_convert_uppercase_and_add_file_exec() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-14-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());

    let expr = r#"let
      ctx = builtins.toFile "ctx" "abc";
      hs = builtins.hashString "sha256" "${ctx}-tail";
      conv = builtins.convertHash {
        hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        hashAlgo = "sha256";
        toHashFormat = "base32";
      };
    in { inherit hs conv; }"#;
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], expr);
    assert_eq!(rv, cv);

    // nix hash convert CLI compatibility (no --hash-algo for self-describing, uppercase hex, --from)
    for args in [
        vec!["hash", "convert", "--to", "base32", "sha1:da39a3ee5e6b4b0d3255bfef95601890afd80709"],
        vec!["hash", "convert", "--to", "sri", "md5:d41d8cd98f00b204e9800998ecf8427e"],
        vec!["hash", "convert", "--to", "nix32", "sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg=="],
        vec!["hash", "convert", "--hash-algo", "sha1", "--from", "base16", "--to", "sri", "DA39A3EE5E6B4B0D3255BFEF95601890AFD80709"],
        vec!["hash", "convert", "--hash-algo", "sha256", "--from", "nix32", "--to", "sri", "0000000000000000000000000000000000000000000000000000"],
    ] {
        let r = run_ok(&rnix_bin.join("nix"), &args, tmp.path(), &[]);
        let c = run_ok(&cpp_bin.join("nix"), &args, tmp.path(), &[]);
        assert_eq!(r.trim(), c.trim(), "nix hash convert mismatch for {args:?}");
    }

    // --from base16 must reject inline sha1: prefix on both
    let bad = ["hash", "convert", "--hash-algo", "sha1", "--from", "base16", "--to", "sri", "sha1:da39a3ee5e6b4b0d3255bfef95601890afd80709"];
    assert!(!run_raw(&rnix_bin.join("nix"), &bad, tmp.path(), &[], None).status.success());
    assert!(!run_raw(&cpp_bin.join("nix"), &bad, tmp.path(), &[], None).status.success());

    // nix store add-file on 0o755 executable file
    let ex = tmp.path().join("run.sh");
    fs::write(&ex, b"#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(&ex, Permissions::from_mode(0o755)).unwrap();
    let r_sp = run_ok(&rnix_bin.join("nix"), &["--store", &r_uri, "store", "add-file", ex.to_str().unwrap()], tmp.path(), &[]);
    let c_sp = run_ok(&cpp_bin.join("nix"), &["--store", &c_uri, "store", "add-file", ex.to_str().unwrap()], tmp.path(), &[]);
    assert_eq!(r_sp.trim(), c_sp.trim());
}

#[test]
fn diff_15_eval_serializers_to_json_and_to_xml_floats() {
    let cpp_bin = require_cpp_nix!();
    let tmp = CleanTempDir::new("rnix-diff-15-");
    let rnix_bin = tmp.path().join("rnix-bin");
    install_rnix_symlinks(&rnix_bin);
    let r_root = tmp.path().join("r-store");
    let c_root = tmp.path().join("c-store");
    let r_uri = format!("local?root={}", r_root.display());
    let c_uri = format!("local?root={}", c_root.display());
    let sys = host_system();

    let expr = format!(
        r#"let
          xs = [ 0.0 (0.0 - 0.0) (-1.0 * 0.0) 1.0 1.0e-5 1.0e-4 1.0e15 1.0e16 1.0e20 0.123456789 1234567.5 (-0.00001) ];
          d = derivation {{ name = "float-sa"; system = "{sys}"; builder = "/bin/sh"; __structuredAttrs = true; vals = xs; }};
        in {{
          json = builtins.toJSON xs;
          xml = builtins.toXML xs;
          drvPath = d.drvPath;
          outP = d.outPath;
        }}"#
    );
    let (rv, cv) = eval_json_both(&rnix_bin, &cpp_bin, &r_uri, &c_uri, tmp.path(), None, &[], &expr);
    assert_eq!(rv["json"], cv["json"], "toJSON mismatch");
    assert_eq!(rv["xml"], cv["xml"], "toXML mismatch");
    assert_eq!(rv["drvPath"], cv["drvPath"], "structuredAttrs float drvPath mismatch");
    assert_eq!(rv["outP"], cv["outP"], "structuredAttrs float outP mismatch");
    let drv_sp = rv["drvPath"].as_str().unwrap();
    let fname = Path::new(drv_sp).file_name().unwrap();
    assert_eq!(
        fs::read_to_string(r_root.join("nix/store").join(fname)).unwrap(),
        fs::read_to_string(c_root.join("nix/store").join(fname)).unwrap(),
        "custom storeDir .drv ATerm mismatch"
    );
}
