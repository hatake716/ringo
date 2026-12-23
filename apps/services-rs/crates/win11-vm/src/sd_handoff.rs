use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::Builder;

use crate::{optional_sysfs, parse_major_minor, timed_command, GPU};

pub const PROTOCOL: &str = "win11-sd-handoff-v1";
pub const LABEL: &str = "io.takeshi.sd.managed";
pub const DEFAULT_STATE_ROOT: &str = "/home/takeshi/docker/sd-webui";
pub const DEFAULT_DOCKER_SOCK: &str = "/var/run/docker.sock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseError(pub String);

impl std::fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReleaseError {}

pub trait DockerOps {
    fn run_docker(&self, socket: &Path, args: &[&str]) -> Result<String, ReleaseError>;
    fn dev_rdev(&self, path: &Path) -> Result<(u32, u64), ReleaseError>;
}

pub struct RealDockerOps {
    pub docker_bin: String,
    pub dev_root: PathBuf,
}

impl DockerOps for RealDockerOps {
    fn run_docker(&self, socket: &Path, args: &[&str]) -> Result<String, ReleaseError> {
        let timeout = if args.first() == Some(&"stop") { 25 } else { 3 };
        let mut cmd = timed_command(&self.docker_bin, timeout);
        cmd.arg("--host");
        cmd.arg(format!("unix://{}", socket.display()));
        cmd.args(args);
        cmd.env_remove("DOCKER_HOST");
        cmd.env_remove("DOCKER_CONTEXT");
        let output = cmd.output().map_err(|_| {
            ReleaseError(
                "Stable Diffusion の Docker 状態・停止を確認できません。Windows の起動を中止します"
                    .to_string(),
            )
        })?;
        if !output.status.success() {
            return Err(ReleaseError(
                "Stable Diffusion の Docker 状態・停止を確認できません。Windows の起動を中止します"
                    .to_string(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn dev_rdev(&self, path: &Path) -> Result<(u32, u64), ReleaseError> {
        let device = path
            .strip_prefix("/dev")
            .map_err(|e| ReleaseError(e.to_string()))?;
        let meta = fs::metadata(self.dev_root.join(device)).map_err(|_| {
            ReleaseError("Stable Diffusion の GPU 割り当てを確認できません".to_string())
        })?;
        Ok((meta.mode(), meta.rdev()))
    }
}

#[derive(Debug, Serialize)]
struct HoldRequest<'a> {
    protocol: &'a str,
    command: &'a str,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HoldResponse {
    protocol: String,
    status: String,
}

pub struct Releaser {
    pub sysfs: PathBuf,
    pub state_root: PathBuf,
    pub docker_socket: PathBuf,
}

impl Default for Releaser {
    fn default() -> Self {
        Self {
            sysfs: PathBuf::from("/sys"),
            state_root: PathBuf::from(DEFAULT_STATE_ROOT),
            docker_socket: PathBuf::from(DEFAULT_DOCKER_SOCK),
        }
    }
}

fn is_valid_container_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn pid_ns_id(pid: u32) -> Result<(u64, u64), ReleaseError> {
    let meta = fs::metadata(format!("/proc/{pid}/ns/pid")).map_err(|_| {
        ReleaseError(
            "Stable Diffusion の待機状態を確認できません。WebUI を再起動してから再試行してください"
                .to_string(),
        )
    })?;
    Ok((meta.dev(), meta.ino()))
}

fn peer_pid(stream: &UnixStream) -> Result<u32, ReleaseError> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 || cred.pid <= 0 {
        return Err(ReleaseError(
            "Stable Diffusion の待機状態を確認できません。WebUI を再起動してから再試行してください"
                .to_string(),
        ));
    }
    Ok(cred.pid as u32)
}

impl Releaser {
    fn inspect(&self, ops: &dyn DockerOps, container_id: &str) -> Result<Value, ReleaseError> {
        let out = ops.run_docker(&self.docker_socket, &["inspect", container_id])?;
        let arr: Vec<Value> = serde_json::from_str(&out)
            .map_err(|_| ReleaseError("Stable Diffusion のコンテナを特定できません".to_string()))?;
        if arr.len() != 1 || arr[0].get("Id").and_then(Value::as_str) != Some(container_id) {
            return Err(ReleaseError(
                "Stable Diffusion のコンテナを特定できません".to_string(),
            ));
        }
        Ok(arr.into_iter().next().expect("len == 1"))
    }

    pub fn gpu_numbers(&self) -> Result<Vec<u64>, ReleaseError> {
        let drm = self.sysfs.join("bus/pci/devices").join(GPU).join("drm");
        let mut numbers = Vec::new();
        let Some(entries) = optional_sysfs(fs::read_dir(&drm)).map_err(ReleaseError)? else {
            return Ok(numbers);
        };
        for entry in entries {
            let path = entry
                .map_err(|e| ReleaseError(e.to_string()))?
                .path()
                .join("dev");
            if let Some(text) = optional_sysfs(fs::read_to_string(&path)).map_err(ReleaseError)? {
                numbers.push(parse_major_minor(&text).ok_or_else(|| {
                    ReleaseError(format!("{} のデバイス番号が不正です", path.display()))
                })?);
            }
        }
        Ok(numbers)
    }

    pub fn is_target(
        &self,
        info: &Value,
        numbers: &[u64],
        ops: &dyn DockerOps,
    ) -> Result<bool, ReleaseError> {
        let label = info
            .get("Config")
            .and_then(|config| config.get("Labels"))
            .and_then(|labels| labels.get(LABEL))
            .and_then(Value::as_str);
        let name = info.get("Name").and_then(Value::as_str).unwrap_or("");
        if label != Some("1") || !matches!(name, "/sd-gpu0" | "/sd-gpu1") {
            return Ok(false);
        }
        let Some(devices) = info
            .pointer("/HostConfig/Devices")
            .and_then(Value::as_array)
        else {
            return Ok(false);
        };
        for dev in devices {
            let Some(host_path) = dev.get("PathOnHost").and_then(Value::as_str) else {
                continue;
            };
            if host_path.starts_with("/dev/dri/") {
                let (mode, rdev) = ops.dev_rdev(Path::new(host_path))?;
                let is_chr = (mode & libc::S_IFMT) == libc::S_IFCHR;
                if is_chr && numbers.contains(&rdev) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn validate(&self, info: &Value) -> Result<PathBuf, ReleaseError> {
        let name = info
            .get("Name")
            .and_then(Value::as_str)
            .ok_or_else(|| ReleaseError("Stable Diffusion のコンテナを特定できません".into()))?;
        let state = info
            .get("State")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ReleaseError(
                    "Stable Diffusion は起動・停止途中です。完了後に再試行してください".into(),
                )
            })?;
        let running = state
            .get("Running")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let paused = state
            .get("Paused")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let restarting = state
            .get("Restarting")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let dead = state.get("Dead").and_then(Value::as_bool).unwrap_or(false);
        let pid = state.get("Pid").and_then(Value::as_i64).unwrap_or(0);
        if !running || paused || restarting || dead || pid <= 0 {
            return Err(ReleaseError(
                "Stable Diffusion は起動・停止途中です。完了後に再試行してください".to_string(),
            ));
        }

        let restart_policy = info
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str);
        if restart_policy != Some("no") {
            return Err(ReleaseError(
                "Stable Diffusion に自動再起動設定があるため、自動停止できません".to_string(),
            ));
        }
        let pid_mode = info
            .pointer("/HostConfig/PidMode")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !pid_mode.is_empty() {
            return Err(ReleaseError(
                "Stable Diffusion の PID 名前空間が専用ではないため停止しません".to_string(),
            ));
        }

        let expected = self
            .state_root
            .join(name.strip_prefix("/sd-").unwrap_or(name));
        let mounts = info
            .get("Mounts")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ReleaseError("Stable Diffusion のデータディレクトリが想定と異なります".into())
            })?;
        let state_mounts: Vec<&Value> = mounts
            .iter()
            .filter(|m| m.get("Destination").and_then(Value::as_str) == Some("/state"))
            .collect();
        if state_mounts.len() != 1
            || state_mounts[0].get("Type").and_then(Value::as_str) != Some("bind")
            || state_mounts[0]
                .get("Source")
                .and_then(Value::as_str)
                .map(Path::new)
                != Some(expected.as_path())
        {
            return Err(ReleaseError(
                "Stable Diffusion のデータディレクトリが想定と異なります".to_string(),
            ));
        }
        Ok(expected.join("win11-handoff.sock"))
    }

    pub fn hold(&self, info: &Value) -> Result<UnixStream, ReleaseError> {
        let sock_path = self.validate(info)?;
        let sock_err = || {
            ReleaseError(
                "Stable Diffusion の待機状態を確認できません。WebUI を再起動してから再試行してください"
                    .to_string(),
            )
        };
        let meta = fs::symlink_metadata(&sock_path).map_err(|_| sock_err())?;
        if !meta.file_type().is_socket() {
            return Err(sock_err());
        }
        let mut stream = UnixStream::connect(&sock_path).map_err(|_| sock_err())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(|_| sock_err())?;
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .map_err(|_| sock_err())?;

        let peer = peer_pid(&stream)?;
        let init_pid = info
            .pointer("/State/Pid")
            .and_then(Value::as_u64)
            .and_then(|p| u32::try_from(p).ok())
            .ok_or_else(sock_err)?;
        if pid_ns_id(peer)? != pid_ns_id(init_pid)? {
            return Err(ReleaseError(
                "Stable Diffusion の確認用接続が実行中プロセスと一致しません".to_string(),
            ));
        }

        let payload = serde_json::to_string(&HoldRequest {
            protocol: PROTOCOL,
            command: "hold",
        })
        .map_err(|_| sock_err())?;
        stream
            .write_all(format!("{payload}\n").as_bytes())
            .map_err(|_| sock_err())?;

        let mut reader = BufReader::new((&stream).take(1024));
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).map_err(|_| sock_err())?;
        if bytes == 0 || !line.ends_with('\n') {
            return Err(sock_err());
        }
        let resp: HoldResponse = serde_json::from_str(line.trim_end()).map_err(|_| sock_err())?;
        if resp.protocol != PROTOCOL {
            return Err(ReleaseError(
                "Stable Diffusion の待機状態を確認できないため停止しません".to_string(),
            ));
        }
        match resp.status.as_str() {
            "busy" => Err(ReleaseError(
                "Stable Diffusion が画像生成・処理中、またはキュー待ちです。完了後に Windows を起動してください"
                    .to_string(),
            )),
            "held" => {
                drop(reader);
                Ok(stream)
            }
            _ => Err(ReleaseError(
                "Stable Diffusion の待機状態を確認できないため停止しません".to_string(),
            )),
        }
    }

    fn identity(info: &Value) -> [Option<&Value>; 6] {
        [
            info.get("Id"),
            info.get("Name"),
            info.get("State"),
            info.get("Config"),
            info.get("HostConfig"),
            info.get("Mounts"),
        ]
    }

    pub fn release(&self, ops: &dyn DockerOps) -> Result<(), ReleaseError> {
        if !self.docker_socket.exists() {
            return Ok(());
        }
        let ps_out = ops.run_docker(
            &self.docker_socket,
            &[
                "ps",
                "--quiet",
                "--no-trunc",
                "--filter",
                &format!("label={LABEL}=1"),
            ],
        )?;
        let ids: Vec<&str> = ps_out.split_whitespace().collect();
        if ids.iter().any(|id| !is_valid_container_id(id)) {
            return Err(ReleaseError(
                "Docker のコンテナ一覧を確認できません".to_string(),
            ));
        }

        let numbers = self.gpu_numbers()?;
        let mut targets = Vec::new();
        for id in ids {
            let info = self.inspect(ops, id)?;
            if self.is_target(&info, &numbers, ops)? {
                targets.push(info);
            }
        }
        if targets.len() > 2 {
            return Err(ReleaseError(
                "Stable Diffusion の対象コンテナ数が想定と異なります".to_string(),
            ));
        }

        let mut held_streams = Vec::with_capacity(targets.len());
        for info in &targets {
            held_streams.push(self.hold(info)?);
        }

        for info in &targets {
            let id = info.get("Id").and_then(Value::as_str).unwrap_or("");
            let current = self.inspect(ops, id)?;
            if Self::identity(&current) != Self::identity(info) {
                return Err(ReleaseError(
                    "Stable Diffusion の状態が変化したため停止を中止します".to_string(),
                ));
            }
            ops.run_docker(&self.docker_socket, &["stop", "--timeout", "20", id])?;
            let stopped = self.inspect(ops, id)?;
            let st = stopped.get("State").and_then(Value::as_object);
            let running = st
                .and_then(|s| s.get("Running"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let restarting = st
                .and_then(|s| s.get("Restarting"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let pid = st
                .and_then(|s| s.get("Pid"))
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            if running || restarting || pid != 0 {
                return Err(ReleaseError(
                    "Stable Diffusion の停止を確認できません".to_string(),
                ));
            }
            let cname = info
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_start_matches('/');
            eprintln!("win11-sd: 待機中の {cname} を停止して GPU を解放しました");
        }
        drop(held_streams);
        Ok(())
    }
}

pub fn run_release_cli(args: &[String]) -> Result<(), String> {
    let mut releaser = Releaser::default();
    let mut dev_root = PathBuf::from("/dev");
    let mut docker = env::var("WIN11_DOCKER").unwrap_or_else(|_| "docker".to_string());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sysfs" => {
                i += 1;
                releaser.sysfs = PathBuf::from(args.get(i).ok_or("--sysfs に値が必要")?);
            }
            "--state-root" => {
                i += 1;
                releaser.state_root = PathBuf::from(args.get(i).ok_or("--state-root に値が必要")?);
            }
            "--dev-root" => {
                i += 1;
                dev_root = PathBuf::from(args.get(i).ok_or("--dev-root に値が必要")?);
            }
            "--docker-socket" => {
                i += 1;
                releaser.docker_socket =
                    PathBuf::from(args.get(i).ok_or("--docker-socket に値が必要")?);
            }
            "--docker-bin" => {
                i += 1;
                docker = args.get(i).ok_or("--docker-bin に値が必要")?.to_string();
            }
            other => return Err(format!("不明な引数: {other}")),
        }
        i += 1;
    }
    let ops = RealDockerOps {
        docker_bin: docker,
        dev_root,
    };
    releaser.release(&ops).map_err(|e| e.0)
}

pub fn install_handoff_extension(source: &Path, root: &Path) -> Result<(), String> {
    let data = fs::read(source)
        .map_err(|e| format!("拡張ファイル {} を読めません: {e}", source.display()))?;
    for gpu in ["gpu0", "gpu1"] {
        let directory = root.join(gpu);
        if !directory.exists() {
            continue;
        }
        let mut last = directory.clone();
        for part in [
            directory.clone(),
            directory.join("extensions"),
            directory.join("extensions/win11-handoff"),
            directory.join("extensions/win11-handoff/scripts"),
        ] {
            if !part.exists() {
                if let Err(e) = fs::create_dir(&part) {
                    if !part.exists() {
                        return Err(format!("ディレクトリ作成に失敗 ({}): {e}", part.display()));
                    }
                }
                let _ = fs::set_permissions(&part, fs::Permissions::from_mode(0o755));
            }
            let meta = fs::symlink_metadata(&part)
                .map_err(|e| format!("配置先の確認に失敗 ({}): {e}", part.display()))?;
            if !meta.file_type().is_dir() {
                return Err(format!(
                    "Stable Diffusion 拡張の配置先が通常のディレクトリではありません: {}",
                    part.display()
                ));
            }
            last = part;
        }
        let destination = last.join("win11_handoff.py");
        let mut tmp = Builder::new()
            .prefix(".win11-handoff-")
            .tempfile_in(&last)
            .map_err(|e| format!("一時ファイル作成に失敗: {e}"))?;
        tmp.as_file_mut()
            .write_all(&data)
            .map_err(|e| format!("書き込み失敗: {e}"))?;
        tmp.as_file()
            .sync_all()
            .map_err(|e| format!("同期失敗: {e}"))?;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|e| format!("権限設定に失敗: {e}"))?;
        tmp.persist(&destination)
            .map_err(|e| format!("配置に失敗 ({}): {}", destination.display(), e.error))?;
    }
    Ok(())
}

pub fn run_install_cli(args: &[String]) -> Result<(), String> {
    if unsafe { libc::geteuid() } == 0 {
        return Err("Stable Diffusion の所有ユーザーとして実行してください".to_string());
    }
    if args.is_empty() || args.len() > 2 {
        return Err(
            "使用方法: win11-install-sd-handoff <sd-handoff-extension.py> [state_root]".to_string(),
        );
    }
    let root = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_STATE_ROOT));
    install_handoff_extension(Path::new(&args[0]), &root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;

    struct FakeDocker {
        info: RefCell<Value>,
        commands: RefCell<Vec<Vec<String>>>,
        inspect_count: RefCell<usize>,
        change_before_stop: bool,
        stop_succeeds: bool,
        lock_held_check: Option<Arc<AtomicBool>>,
        rdev_val: RefCell<u64>,
    }

    impl DockerOps for FakeDocker {
        fn run_docker(&self, _socket: &Path, args: &[&str]) -> Result<String, ReleaseError> {
            self.commands
                .borrow_mut()
                .push(args.iter().map(|s| (*s).to_string()).collect());
            match args[0] {
                "ps" => Ok(self.info.borrow()["Id"].as_str().unwrap().to_string()),
                "inspect" => {
                    let mut count = self.inspect_count.borrow_mut();
                    *count += 1;
                    if self.change_before_stop && *count == 2 {
                        self.info.borrow_mut()["State"]["StartedAt"] =
                            Value::String("changed".into());
                    }
                    Ok(serde_json::json!([self.info.borrow().clone()]).to_string())
                }
                "stop" => {
                    if let Some(flag) = &self.lock_held_check {
                        assert!(
                            flag.load(Ordering::SeqCst),
                            "generation lock was released before stop"
                        );
                    }
                    if self.stop_succeeds {
                        let mut info = self.info.borrow_mut();
                        info["State"]["Running"] = Value::Bool(false);
                        info["State"]["Pid"] = serde_json::json!(0);
                    }
                    Ok(self.info.borrow()["Id"].as_str().unwrap().to_string())
                }
                other => panic!("unexpected docker command: {other}"),
            }
        }

        fn dev_rdev(&self, _path: &Path) -> Result<(u32, u64), ReleaseError> {
            Ok((libc::S_IFCHR, *self.rdev_val.borrow()))
        }
    }

    fn spawn_mock_handoff_server(
        sock_path: PathBuf,
        status_reply: &'static str,
        held_flag: Arc<AtomicBool>,
    ) {
        let listener = UnixListener::bind(&sock_path).unwrap();
        thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                let held_flag = Arc::clone(&held_flag);
                thread::spawn(move || {
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_ok() {
                        if status_reply == "held" {
                            held_flag.store(true, Ordering::SeqCst);
                        }
                        let mut s = stream;
                        let msg = serde_json::json!({"protocol": PROTOCOL, "status": status_reply})
                            .to_string();
                        let _ = s.write_all(format!("{msg}\n").as_bytes());
                        if status_reply == "held" {
                            let mut buf = [0u8; 16];
                            while let Ok(n) = std::io::Read::read(&mut s, &mut buf) {
                                if n == 0 {
                                    break;
                                }
                            }
                            held_flag.store(false, Ordering::SeqCst);
                        }
                    }
                });
            }
        });
    }

    fn base_container_info(state_dir: &Path) -> Value {
        serde_json::json!({
            "Id": "a".repeat(64),
            "Name": "/sd-gpu1",
            "State": {
                "Running": true,
                "Paused": false,
                "Restarting": false,
                "Dead": false,
                "Pid": std::process::id(),
                "StartedAt": "unchanged"
            },
            "Config": {
                "Labels": { LABEL: "1" }
            },
            "HostConfig": {
                "RestartPolicy": { "Name": "no" },
                "Devices": [{ "PathOnHost": "/dev/dri/renderD999" }]
            },
            "Mounts": [{
                "Type": "bind",
                "Destination": "/state",
                "Source": state_dir.to_str().unwrap()
            }]
        })
    }

    #[test]
    fn host_stops_idle_container_while_holding_socket_and_rejects_busy_or_unverified() {
        let temp = tempfile::TempDir::new().unwrap();
        let sysfs = temp.path().join("sys");
        let drm = sysfs
            .join("bus/pci/devices")
            .join(GPU)
            .join("drm/renderD129");
        fs::create_dir_all(&drm).unwrap();
        fs::write(drm.join("dev"), "226:129\n").unwrap();

        let state_dir = temp.path().join("gpu1");
        fs::create_dir_all(&state_dir).unwrap();
        let docker_socket = temp.path().join("docker.sock");
        fs::write(&docker_socket, b"").unwrap();
        let sock_path = state_dir.join("win11-handoff.sock");
        let held_flag = Arc::new(AtomicBool::new(false));
        spawn_mock_handoff_server(sock_path, "held", Arc::clone(&held_flag));

        let releaser = Releaser {
            sysfs: sysfs.clone(),
            state_root: temp.path().to_path_buf(),
            docker_socket: docker_socket.clone(),
        };
        let docker = FakeDocker {
            info: RefCell::new(base_container_info(&state_dir)),
            commands: RefCell::new(Vec::new()),
            inspect_count: RefCell::new(0),
            change_before_stop: false,
            stop_succeeds: true,
            lock_held_check: Some(Arc::clone(&held_flag)),
            rdev_val: RefCell::new(libc::makedev(226, 129)),
        };

        releaser.release(&docker).unwrap();
        assert_eq!(*docker.inspect_count.borrow(), 3);
        assert_eq!(
            docker
                .commands
                .borrow()
                .iter()
                .filter(|c| c[0] == "stop")
                .count(),
            1
        );

        // Busy SD aborts without stopping
        let state_busy = temp.path().join("gpu0");
        fs::create_dir_all(&state_busy).unwrap();
        let busy_flag = Arc::new(AtomicBool::new(false));
        spawn_mock_handoff_server(state_busy.join("win11-handoff.sock"), "busy", busy_flag);
        let mut busy_info = base_container_info(&state_busy);
        busy_info["Name"] = Value::String("/sd-gpu0".into());
        let docker_busy = FakeDocker {
            info: RefCell::new(busy_info),
            commands: RefCell::new(Vec::new()),
            inspect_count: RefCell::new(0),
            change_before_stop: false,
            stop_succeeds: true,
            lock_held_check: None,
            rdev_val: RefCell::new(libc::makedev(226, 129)),
        };
        let err = releaser.release(&docker_busy).unwrap_err();
        assert!(err.0.contains("画像生成"));
        assert!(!docker_busy.commands.borrow().iter().any(|c| c[0] == "stop"));
    }

    #[test]
    fn overlong_or_unknown_hold_response_cannot_authorize_stop() {
        let temp = tempfile::TempDir::new().unwrap();
        let state = temp.path().join("gpu1");
        fs::create_dir(&state).unwrap();
        let path = state.join("win11-handoff.sock");
        let server = UnixListener::bind(&path).unwrap();
        let info = base_container_info(&state);
        let releaser = Releaser {
            state_root: temp.path().to_path_buf(),
            ..Default::default()
        };
        let replies = [
            format!("{}\n", " ".repeat(2048)),
            format!(r#"{{"protocol":"{PROTOCOL}","status":"held","extra":true}}"#) + "\n",
        ];
        let responder = thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = server.accept().unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        assert!(releaser.hold(&info).is_err());
        assert!(releaser.hold(&info).is_err());
        responder.join().unwrap();
    }

    #[test]
    fn install_writes_regular_copy_and_refuses_symlink_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("gpu1")).unwrap();
        let source = root.join("source");
        fs::write(&source, b"version1").unwrap();
        install_handoff_extension(&source, root).unwrap();
        let target = root.join("gpu1/extensions/win11-handoff/scripts/win11_handoff.py");
        assert_eq!(fs::read_to_string(&target).unwrap(), "version1");
        assert!(!fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!root.join("gpu0").exists());

        let bad_root = root.join("bad");
        fs::create_dir_all(bad_root.join("gpu1")).unwrap();
        let elsewhere = bad_root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, bad_root.join("gpu1/extensions")).unwrap();
        assert!(install_handoff_extension(&source, &bad_root).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}
