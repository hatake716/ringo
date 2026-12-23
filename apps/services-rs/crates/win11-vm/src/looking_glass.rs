use std::env;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Local;
use url::Url;

use crate::{timed_command, DOMAIN, SUDO_BIN, UUID};

pub const SHM_PATH: &str = "/dev/shm/looking-glass-win11";
pub const SHM_BYTES: u64 = 128 * 1024 * 1024;
pub const REBOOT_MARKER: &str = "/run/win11-reboot.requested";
const PCI_GUEST_GPU: &str = "/sys/bus/pci/devices/0000:0b:00.0";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub start: bool,
    pub check: bool,
    pub windowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShmError {
    Value(String),
    Permission(String),
}

impl ShmError {
    pub fn message(&self) -> &str {
        match self {
            ShmError::Value(m) | ShmError::Permission(m) => m,
        }
    }
}

pub trait LaunchOps {
    fn guest_gpu_exists(&self) -> bool;
    fn run_command(
        &self,
        cmd: &[String],
        env_vars: &[(&str, &str)],
        timeout_secs: u32,
    ) -> Result<(i32, String, String), String>;
    fn sleep(&self, dur: Duration);
}

pub struct RealLaunchOps;

impl LaunchOps for RealLaunchOps {
    fn guest_gpu_exists(&self) -> bool {
        Path::new(PCI_GUEST_GPU).exists()
    }

    fn run_command(
        &self,
        cmd: &[String],
        env_vars: &[(&str, &str)],
        timeout_secs: u32,
    ) -> Result<(i32, String, String), String> {
        let mut command = timed_command(&cmd[0], timeout_secs);
        command.args(&cmd[1..]);
        for (k, v) in env_vars {
            command.env(k, v);
        }
        let output = command
            .output()
            .map_err(|e| format!("{} の実行に失敗: {e}", cmd[0]))?;
        Ok((
            output.status.code().unwrap_or(1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    fn sleep(&self, dur: Duration) {
        thread::sleep(dur);
    }
}

pub fn hook_message(stderr: &str) -> String {
    let text = stderr.trim();
    let marker = "unexpected exit status";
    if !text.contains("Hook script execution failed") {
        return text.to_string();
    }
    let Some((_, after)) = text.split_once(marker) else {
        return text.to_string();
    };
    after
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .last()
        .map(str::to_string)
        .unwrap_or_else(|| text.to_string())
}

pub fn virsh(ops: &dyn LaunchOps, args: &[&str]) -> Result<String, String> {
    let is_start = args.first().copied() == Some("start");
    let mut cmd = vec!["virsh".to_string()];
    if !is_start {
        cmd.push("--readonly".to_string());
    }
    cmd.push("-c".to_string());
    cmd.push("qemu:///system".to_string());
    cmd.extend(args.iter().map(|s| (*s).to_string()));
    let timeout = if is_start { 180 } else { 90 };
    let (code, stdout, stderr) = ops.run_command(&cmd, &[("LC_ALL", "C")], timeout)?;
    if code != 0 {
        return Err(hook_message(&stderr));
    }
    Ok(stdout.trim().to_string())
}

pub fn start_domain(ops: &dyn LaunchOps, helper: Option<&str>) -> Result<(), String> {
    if let Some(h) = helper.filter(|s| !s.is_empty()) {
        let cmd = vec![SUDO_BIN.to_string(), "-n".to_string(), h.to_string()];
        let (code, _, stderr) = ops.run_command(&cmd, &[("LC_ALL", "C")], 180)?;
        if code == 0 {
            return Ok(());
        }
        if !stderr.trim_start().starts_with("sudo:") {
            return Err(hook_message(&stderr));
        }
    }
    virsh(ops, &["start", DOMAIN])?;
    Ok(())
}

pub fn client_command(uri: &str, shm: &Path, fullscreen: bool) -> Result<Vec<String>, String> {
    let parsed =
        Url::parse(uri).map_err(|_| "SPICE の接続先がローカル専用ではありません".to_string())?;
    let host_raw = parsed.host_str().unwrap_or("");
    let host = host_raw.trim_start_matches('[').trim_end_matches(']');
    if parsed.scheme() != "spice"
        || !matches!(host, "127.0.0.1" | "localhost" | "::1")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().unwrap_or(0) == 0
    {
        return Err("SPICE の接続先がローカル専用ではありません".to_string());
    }
    let port = parsed.port().expect("checked above");
    Ok(vec![
        "looking-glass-client".to_string(),
        "-f".to_string(),
        shm.to_string_lossy().into_owned(),
        format!("spice:host={host}"),
        format!("spice:port={port}"),
        "spice:audio=no".to_string(),
        "spice:clipboard=no".to_string(),
        "input:releaseKeysOnFocusLoss=yes".to_string(),
        "input:escapeKey=29".to_string(),
        "input:escapeShift=yes".to_string(),
        "win:title=Windows 11 (Looking Glass)".to_string(),
        "win:size=1280x720".to_string(),
        format!("win:fullScreen={}", if fullscreen { "yes" } else { "no" }),
    ])
}

pub fn check_shm(path: &Path) -> Result<(), ShmError> {
    let meta = fs::symlink_metadata(path).map_err(|_| {
        ShmError::Value(
            "共有メモリが128 MiBの通常ファイルではありません。VMの設定と起動状態を確認してください"
                .to_string(),
        )
    })?;
    if !meta.file_type().is_file() || meta.len() != SHM_BYTES {
        return Err(ShmError::Value(
            "共有メモリが128 MiBの通常ファイルではありません。VMの設定と起動状態を確認してください"
                .to_string(),
        ));
    }
    if (meta.mode() & 0o007) != 0 {
        return Err(ShmError::Permission(
            "共有メモリが他のユーザーに公開されています。権限0660を確認してください".to_string(),
        ));
    }
    let c_path = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| ShmError::Permission("共有メモリのパスが不正です".to_string()))?;
    let rc = unsafe { libc::access(c_path.as_ptr(), libc::R_OK | libc::W_OK) };
    if rc != 0 {
        return Err(ShmError::Permission(
            "共有メモリの読み書き権限がありません".to_string(),
        ));
    }
    Ok(())
}

pub fn wait_for_reboot(
    reboot_marker: &Path,
    ops: &dyn LaunchOps,
    timeout: Duration,
    interval: Duration,
) -> Result<bool, String> {
    if !reboot_marker.exists() {
        return Ok(false);
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let state = virsh(ops, &["domstate", DOMAIN])?;
        if !reboot_marker.exists() {
            if state == "running" {
                return Ok(true);
            }
            if state == "shut off" {
                return Err(
                    "Windows を起動し直せませんでした。win11-gpu status で GPU の状態を確認してください"
                        .to_string(),
                );
            }
        }
        ops.sleep(interval);
    }
    Err("Windows の再起動が時間内に終わりませんでした".to_string())
}

pub fn parse_args(args: &[String]) -> Result<Option<LaunchOptions>, String> {
    let mut opts = LaunchOptions::default();
    for arg in args {
        match arg.as_str() {
            "--start" => opts.start = true,
            "--check" => opts.check = true,
            "--windowed" => opts.windowed = true,
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("不明なオプション: {other}")),
        }
    }
    Ok(Some(opts))
}

pub fn run_with_ops(
    opts: &LaunchOptions,
    ops: &dyn LaunchOps,
    shm: &Path,
    reboot_marker: &Path,
    start_helper: Option<&str>,
) -> Result<i32, String> {
    if !ops.guest_gpu_exists() {
        return Err(
            "ASRock GPU (0000:0b:00.0) がPCI上に見つかりません。GPUの検出が復旧するまでVMは起動しません"
                .to_string(),
        );
    }
    if virsh(ops, &["domuuid", DOMAIN])? != UUID {
        return Err("VM の UUID が一致しません".to_string());
    }
    let mut state = virsh(ops, &["domstate", DOMAIN])?;
    if state == "shut off" && opts.start && !opts.check {
        start_domain(ops, start_helper)?;
        state = virsh(ops, &["domstate", DOMAIN])?;
    }
    if state != "running" {
        return Err(
            "win11 は稼働していません。--start を指定するか virt-manager から起動してください"
                .to_string(),
        );
    }
    check_shm(shm).map_err(|e| e.message().to_string())?;
    let display = virsh(ops, &["domdisplay", DOMAIN, "--type", "spice"])?;
    let mut command = client_command(&display, shm, !opts.windowed)?;
    if opts.check {
        println!("win11: 共有メモリとローカル SPICE の検査に合格しました");
        return Ok(0);
    }

    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })));
    let lock_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(runtime.join("win11-looking-glass.lock"))
        .map_err(|e| e.to_string())?;
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err("Looking Glass の win11 ウィンドウは既に起動しています".to_string());
    }

    let state_home = env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/state")
        });
    let logs = state_home.join("win11-looking-glass");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&logs)
        .map_err(|e| e.to_string())?;

    loop {
        let stamp = Local::now().format("client-%Y%m%d-%H%M%S-%6f.log");
        let log_path = logs.join(stamp.to_string());
        let log_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&log_path)
            .map_err(|e| e.to_string())?;
        fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        println!("Looking Glass のログ: {}", log_path.display());

        let stderr_file = log_file.try_clone().map_err(|e| e.to_string())?;
        let status = Command::new(&command[0])
            .args(&command[1..])
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(stderr_file))
            .status()
            .map_err(|e| format!("looking-glass-client の起動に失敗: {e}"))?;
        let code = status.code().unwrap_or(1);

        if !wait_for_reboot(
            reboot_marker,
            ops,
            Duration::from_secs(600),
            Duration::from_secs(1),
        )? {
            return Ok(code);
        }
        check_shm(shm).map_err(|e| e.message().to_string())?;
        let next_display = virsh(ops, &["domdisplay", DOMAIN, "--type", "spice"])?;
        command = client_command(&next_display, shm, !opts.windowed)?;
    }
}

pub fn run(args: &[String]) -> Result<i32, String> {
    let Some(opts) = parse_args(args)? else {
        println!("使い方: win11-looking-glass [--start] [--check] [--windowed]");
        return Ok(0);
    };
    let helper = env::var("WIN11_START_HELPER").ok();
    run_with_ops(
        &opts,
        &RealLaunchOps,
        Path::new(SHM_PATH),
        Path::new(REBOOT_MARKER),
        helper.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    type MockCall = (Vec<String>, Option<Vec<(String, String)>>, u32);

    struct MockLaunchOps {
        gpu_exists: bool,
        responses: RefCell<VecDeque<Result<(i32, String, String), String>>>,
        calls: RefCell<Vec<MockCall>>,
        sleeps: RefCell<Vec<Duration>>,
        after_call: Option<Box<dyn Fn(usize)>>,
    }

    impl MockLaunchOps {
        fn new(gpu_exists: bool, responses: Vec<Result<(i32, String, String), String>>) -> Self {
            Self {
                gpu_exists,
                responses: RefCell::new(VecDeque::from(responses)),
                calls: RefCell::new(Vec::new()),
                sleeps: RefCell::new(Vec::new()),
                after_call: None,
            }
        }
    }

    impl LaunchOps for MockLaunchOps {
        fn guest_gpu_exists(&self) -> bool {
            self.gpu_exists
        }

        fn run_command(
            &self,
            cmd: &[String],
            env_vars: &[(&str, &str)],
            timeout_secs: u32,
        ) -> Result<(i32, String, String), String> {
            let idx = self.calls.borrow().len();
            self.calls.borrow_mut().push((
                cmd.to_vec(),
                Some(
                    env_vars
                        .iter()
                        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                        .collect(),
                ),
                timeout_secs,
            ));
            let res = self
                .responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok((0, String::new(), String::new())));
            if let Some(cb) = &self.after_call {
                cb(idx);
            }
            res
        }

        fn sleep(&self, dur: Duration) {
            self.sleeps.borrow_mut().push(dur);
        }
    }

    #[test]
    fn real_launcher_terminates_an_unresponsive_command() {
        let command = vec!["sleep".to_string(), "5".to_string()];
        let (code, _, _) = RealLaunchOps.run_command(&command, &[], 1).unwrap();
        assert_eq!(code, 124);
    }

    #[test]
    fn hook_failure_shows_only_the_hooks_own_reason() {
        let stderr = "error: Failed to start domain 'win11'\n\
error: Hook script execution failed: internal error: Child process \
(LC_ALL=C PATH=/nix/store/aaa/bin:/nix/store/bbb/bin USER=root \
/var/lib/libvirt/hooks/qemu.d/win11-vfio win11 prepare begin -) \
unexpected exit status 1: win11-vfio: inspect 検査に合格しました\n\
    win11-gpu: ASRock GPU・音声・VFIO を使用中です (obsidian)。\
終了してから再試行してください。PID: 123\n";
        let msg = hook_message(stderr);
        assert_eq!(
            msg,
            "win11-gpu: ASRock GPU・音声・VFIO を使用中です (obsidian)。終了してから再試行してください。PID: 123"
        );
        assert!(!msg.contains("/nix/store"));
        assert_eq!(
            hook_message("error: failed to connect to the hypervisor\n"),
            "error: failed to connect to the hypervisor"
        );
    }

    #[test]
    fn readonly_and_start_helper_invocation_and_fallback() {
        let ops = MockLaunchOps::new(true, vec![Ok((0, "running\n".into(), String::new()))]);
        assert_eq!(virsh(&ops, &["domstate", "win11"]).unwrap(), "running");
        assert_eq!(
            ops.calls.borrow()[0].0,
            vec![
                "virsh",
                "--readonly",
                "-c",
                "qemu:///system",
                "domstate",
                "win11"
            ]
        );

        let ops_helper = MockLaunchOps::new(true, vec![Ok((0, String::new(), String::new()))]);
        start_domain(&ops_helper, Some("/nix/store/x-win11-start")).unwrap();
        assert_eq!(
            ops_helper.calls.borrow()[0].0,
            vec![SUDO_BIN, "-n", "/nix/store/x-win11-start"]
        );
        assert_eq!(ops_helper.calls.borrow()[0].2, 180);

        let ops_fallback = MockLaunchOps::new(
            true,
            vec![
                Ok((1, String::new(), "sudo: a password is required\n".into())),
                Ok((0, String::new(), String::new())),
            ],
        );
        start_domain(&ops_fallback, Some("/nix/store/x-win11-start")).unwrap();
        assert_eq!(
            ops_fallback.calls.borrow()[1].0,
            vec!["virsh", "-c", "qemu:///system", "start", "win11"]
        );

        let ops_fail = MockLaunchOps::new(
            true,
            vec![Ok((
                1,
                String::new(),
                "error: Hook script execution failed: unexpected exit status 1: \n    win11-gpu: ASRock GPU を使用中です (obsidian)\n".into(),
            ))],
        );
        let err = start_domain(&ops_fail, Some("/nix/store/x-win11-start")).unwrap_err();
        assert_eq!(err, "win11-gpu: ASRock GPU を使用中です (obsidian)");
        assert_eq!(ops_fail.calls.borrow().len(), 1);
    }

    #[test]
    fn client_command_enforces_local_spice_and_fullscreen_and_escape() {
        let full = client_command("spice://127.0.0.1:5923", Path::new(SHM_PATH), true).unwrap();
        assert!(full.contains(&"win:fullScreen=yes".to_string()));
        assert!(full.contains(&"spice:port=5923".to_string()));
        assert!(full.contains(&"spice:audio=no".to_string()));
        assert!(full.contains(&"spice:clipboard=no".to_string()));
        assert!(full.contains(&"input:releaseKeysOnFocusLoss=yes".to_string()));
        assert!(full.contains(&"input:escapeKey=29".to_string()));
        assert!(full.contains(&"input:escapeShift=yes".to_string()));
        assert!(!full.contains(&"input:escapeKey=97".to_string()));

        let win = client_command("spice://[::1]:5923", Path::new(SHM_PATH), false).unwrap();
        assert!(win.contains(&"win:fullScreen=no".to_string()));
        assert!(win.contains(&"win:size=1280x720".to_string()));
        assert!(win.contains(&"spice:host=::1".to_string()));

        for bad in [
            "spice://0.0.0.0:5900",
            "spice://example.com:5900",
            "vnc://127.0.0.1:5900",
            "spice://user:secret@127.0.0.1:5900",
            "spice://127.0.0.1",
            "spice://127.0.0.1:0",
        ] {
            assert!(
                client_command(bad, Path::new(SHM_PATH), true).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn shm_permissions_and_size_validation() {
        let dir = tempfile::TempDir::new().unwrap();
        let empty = dir.path().join("empty");
        fs::write(&empty, b"").unwrap();
        assert!(matches!(check_shm(&empty), Err(ShmError::Value(_))));

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&empty, &link).unwrap();
        assert!(matches!(check_shm(&link), Err(ShmError::Value(_))));

        let shm = dir.path().join("shm");
        let f = fs::File::create(&shm).unwrap();
        f.set_len(SHM_BYTES).unwrap();
        fs::set_permissions(&shm, fs::Permissions::from_mode(0o660)).unwrap();
        check_shm(&shm).unwrap();

        fs::set_permissions(&shm, fs::Permissions::from_mode(0o664)).unwrap();
        assert!(matches!(check_shm(&shm), Err(ShmError::Permission(_))));
    }

    #[test]
    fn missing_gpu_and_check_mode_never_start_vm() {
        let ops_no_gpu = MockLaunchOps::new(false, vec![]);
        let dir = tempfile::TempDir::new().unwrap();
        let opts = LaunchOptions {
            start: true,
            check: false,
            windowed: false,
        };
        assert!(run_with_ops(
            &opts,
            &ops_no_gpu,
            &dir.path().join("shm"),
            &dir.path().join("reboot"),
            None,
        )
        .is_err());
        assert!(ops_no_gpu.calls.borrow().is_empty());

        let ops_check = MockLaunchOps::new(
            true,
            vec![
                Ok((0, format!("{UUID}\n"), String::new())),
                Ok((0, "shut off\n".into(), String::new())),
            ],
        );
        let opts_check = LaunchOptions {
            start: true,
            check: true,
            windowed: false,
        };
        assert!(run_with_ops(
            &opts_check,
            &ops_check,
            &dir.path().join("shm"),
            &dir.path().join("reboot"),
            None,
        )
        .is_err());
        assert_eq!(ops_check.calls.borrow().len(), 2);
    }

    #[test]
    fn wait_for_reboot_waits_for_marker_removal_and_running_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let marker = dir.path().join("reboot.requested");
        let ops_plain = MockLaunchOps::new(true, vec![]);
        assert!(
            !wait_for_reboot(&marker, &ops_plain, Duration::from_secs(60), Duration::ZERO,)
                .unwrap()
        );
        assert!(ops_plain.calls.borrow().is_empty());

        fs::write(&marker, b"").unwrap();
        let marker_clone = marker.clone();
        let mut ops = MockLaunchOps::new(
            true,
            vec![
                Ok((0, "in shutdown\n".into(), String::new())),
                Ok((0, "shut off\n".into(), String::new())),
                Ok((0, "running\n".into(), String::new())),
            ],
        );
        ops.after_call = Some(Box::new(move |idx| {
            if idx == 2 {
                let _ = fs::remove_file(&marker_clone);
            }
        }));
        assert!(wait_for_reboot(&marker, &ops, Duration::from_secs(60), Duration::ZERO,).unwrap());
        assert_eq!(ops.sleeps.borrow().len(), 2);

        fs::write(&marker, b"").unwrap();
        let marker_clone2 = marker.clone();
        let mut ops_failed = MockLaunchOps::new(
            true,
            vec![
                Ok((0, "shut off\n".into(), String::new())),
                Ok((0, "shut off\n".into(), String::new())),
            ],
        );
        ops_failed.after_call = Some(Box::new(move |idx| {
            if idx == 1 {
                let _ = fs::remove_file(&marker_clone2);
            }
        }));
        let err = wait_for_reboot(
            &marker,
            &ops_failed,
            Duration::from_secs(60),
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(err.contains("起動し直せませんでした"));
    }
}
