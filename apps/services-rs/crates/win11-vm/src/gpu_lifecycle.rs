use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use win11_libvirt::xml_dom::XmlElement;

use crate::{
    optional_sysfs, parse_int_auto, parse_major_minor, timed_command, AUDIO, DOMAIN, GPU,
    LACT_GPU_ID, UUID,
};

pub const DEFAULT_VM_USED: &str = "/run/win11-gpu-vm.used";
pub const DEFAULT_PREPARED: &str = "/run/win11-gpu.prepared";
pub const DEFAULT_LOCK: &str = "/run/lock/win11-gpu.lock";
pub const DEFAULT_REBOOT: &str = "/run/win11-reboot.requested";
pub const DEFAULT_LACT_MARKER: &str = "/run/win11-gpu/lact-detached";
pub const DEFAULT_LACT_SOCKET: &str = "/run/lactd.sock";

pub const HOST_DRIVERS: [(&str, &str); 2] = [(GPU, "amdgpu"), (AUDIO, "snd_hda_intel")];

fn bdf_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]\z").unwrap())
}

fn lact_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\d+:\s+(\S+)").unwrap())
}

pub fn state_message(state: &str) -> &'static str {
    match state {
        "host" => "ASRock GPU はホストで使用できます",
        "vm" => "ASRock GPU は Windows VM が使用中です。Windows をシャットダウンするとホストへ戻ります",
        "used" => {
            "Windows が使った ASRock GPU を、まだホストへ戻していません。しばらく待っても変わらない場合は sudo win11-gpu restore を実行してください"
        }
        "reserved" => {
            "ASRock GPU は Windows VM 用に予約中です。ホストで使うには sudo win11-gpu restore を実行してください"
        }
        "missing" => {
            "ASRock GPU が PCI 上に見つかりません。ホストを完全に電源オフしてから起動し直してください"
        }
        _ => "不明な GPU 状態です",
    }
}

pub trait LifecycleBackend {
    fn hardware(&self, guard: &str, mode: &str, sysfs: &Path) -> Result<(), String>;
    fn lact_cli(&self, args: &[&str]) -> Result<String, String>;
    fn modprobe(&self, modules: &[&str]) -> Result<(), String>;
    fn release_strata(&self, cmd: &str) -> Result<(), String>;
    fn release_sd(&self, cmd: &str) -> Result<(), String>;
    fn write_sysfs(&self, path: &Path, value: &str) -> Result<(), String>;
    fn block_device_opens(
        &self,
        cgroup: &Path,
        numbers: &BTreeSet<u64>,
    ) -> Result<Box<dyn DropToken>, String>;
    fn virsh_readonly(&self, args: &[&str]) -> Result<String, String>;
    fn virsh_start(&self) -> Result<bool, String>;
    fn host_stopping(&self) -> Result<bool, String>;
    fn sleep(&self, dur: Duration);
}

pub trait DropToken {}
impl<T> DropToken for T where T: 'static {}

struct BpfLinkToken {
    fd: libc::c_int,
    lib: *mut libc::c_void,
}

impl Drop for BpfLinkToken {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
        }
        if !self.lib.is_null() {
            unsafe {
                libc::dlclose(self.lib);
            }
        }
    }
}

pub struct RealLifecycleBackend;

impl LifecycleBackend for RealLifecycleBackend {
    fn hardware(&self, guard: &str, mode: &str, sysfs: &Path) -> Result<(), String> {
        let status = Command::new(guard)
            .arg(mode)
            .arg(sysfs)
            .stdout(Stdio::from(std::io::stderr()))
            .status()
            .map_err(|e| format!("{guard} の実行に失敗: {e}"))?;
        if !status.success() {
            return Err(format!("{guard} {mode} が失敗しました"));
        }
        Ok(())
    }

    fn lact_cli(&self, args: &[&str]) -> Result<String, String> {
        let output = timed_command("lact", 30)
            .arg("cli")
            .args(args)
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| format!("LACT操作に失敗しました: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("LACT操作に失敗しました: {}", stderr.trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn modprobe(&self, modules: &[&str]) -> Result<(), String> {
        let status = Command::new("modprobe")
            .arg("-a")
            .args(modules)
            .status()
            .map_err(|e| format!("modprobe の実行に失敗: {e}"))?;
        if !status.success() {
            return Err("modprobe -a が失敗しました".to_string());
        }
        Ok(())
    }

    fn release_strata(&self, cmd: &str) -> Result<(), String> {
        release_application(cmd, 48)
    }

    fn release_sd(&self, cmd: &str) -> Result<(), String> {
        release_application(cmd, 80)
    }

    fn write_sysfs(&self, path: &Path, value: &str) -> Result<(), String> {
        fs::write(path, format!("{value}\n"))
            .map_err(|e| format!("{} への書き込みに失敗: {e}", path.display()))
    }

    fn block_device_opens(
        &self,
        cgroup: &Path,
        numbers: &BTreeSet<u64>,
    ) -> Result<Box<dyn DropToken>, String> {
        let guard_path = env::var("WIN11_DEVICE_OPEN_GUARD")
            .map_err(|_| "WIN11_DEVICE_OPEN_GUARD が設定されていません".to_string())?;
        let c_lib_path = CString::new(guard_path).map_err(|e| e.to_string())?;
        let lib = unsafe { libc::dlopen(c_lib_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("device-open-guard.so を読み込めません".to_string());
        }
        let sym = CString::new("guard_device_opens").unwrap();
        let func_ptr = unsafe { libc::dlsym(lib, sym.as_ptr()) };
        if func_ptr.is_null() {
            unsafe {
                libc::dlclose(lib);
            }
            return Err("guard_device_opens シンボルが見つかりません".to_string());
        }
        type GuardFn = unsafe extern "C" fn(libc::c_int, *const u64, libc::size_t) -> libc::c_int;
        let guard_fn: GuardFn = unsafe { std::mem::transmute(func_ptr) };

        let mut sorted_devs: Vec<u64> = numbers.iter().copied().collect();
        sorted_devs.sort_unstable();
        let keys: Vec<u64> = sorted_devs
            .into_iter()
            .map(|dev| ((libc::major(dev) as u64) << 32) | (libc::minor(dev) as u64))
            .collect();

        let c_cgroup =
            CString::new(cgroup.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let cgroup_fd = unsafe {
            libc::open(
                c_cgroup.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if cgroup_fd < 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                libc::dlclose(lib);
            }
            return Err(format!(
                "cgroup ディレクトリを開けません ({}): {err}",
                cgroup.display()
            ));
        }

        let link = unsafe { guard_fn(cgroup_fd, keys.as_ptr(), keys.len()) };
        unsafe {
            libc::close(cgroup_fd);
        }
        if link < 0 {
            let err = std::io::Error::from_raw_os_error(-link);
            unsafe {
                libc::dlclose(lib);
            }
            return Err(format!("GPU の一時アクセス制限に失敗しました: {err}"));
        }

        Ok(Box::new(BpfLinkToken { fd: link, lib }))
    }

    fn virsh_readonly(&self, args: &[&str]) -> Result<String, String> {
        let output = timed_command("virsh", 30)
            .args(["--readonly", "-c", "qemu:///system"])
            .args(args)
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| format!("virsh の実行に失敗: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("virsh が失敗しました: {}", stderr.trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn virsh_start(&self) -> Result<bool, String> {
        let status = timed_command("virsh", 240)
            .args(["-c", "qemu:///system", "start", DOMAIN])
            .env("LC_ALL", "C")
            .status()
            .map_err(|e| format!("virsh start の実行に失敗: {e}"))?;
        if !matches!(status.code(), Some(0..=123)) {
            return Err(format!("virsh start の完了を確認できません: {status}"));
        }
        Ok(status.success())
    }

    fn host_stopping(&self) -> Result<bool, String> {
        let output = timed_command("systemctl", 10)
            .arg("is-system-running")
            .output()
            .map_err(|e| format!("systemctl の実行に失敗: {e}"))?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            return Err("ホストの停止状態を確認できません".to_string());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim() == "stopping")
    }

    fn sleep(&self, dur: Duration) {
        thread::sleep(dur);
    }
}

fn release_application(command: &str, timeout_seconds: u32) -> Result<(), String> {
    let output = timed_command(command, timeout_seconds)
        .output()
        .map_err(|e| format!("{command} の実行に失敗: {e}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let msg = stderr
            .trim()
            .lines()
            .last()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or("GPU を使用中のアプリの停止を確認できません");
        return Err(msg.trim().to_string());
    }
    if !stderr.trim().is_empty() {
        eprintln!("{}", stderr.trim_end());
    }
    Ok(())
}

pub struct LactMonitor {
    pub marker: PathBuf,
    pub socket: PathBuf,
}

impl Default for LactMonitor {
    fn default() -> Self {
        Self {
            marker: PathBuf::from(DEFAULT_LACT_MARKER),
            socket: PathBuf::from(DEFAULT_LACT_SOCKET),
        }
    }
}

impl LactMonitor {
    pub fn owned(&self) -> Result<bool, String> {
        match fs::symlink_metadata(&self.marker) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err("LACT返却記録がシンボリックリンクのため中止します".to_string());
                }
                let text = fs::read_to_string(&self.marker).map_err(|e| e.to_string())?;
                if text.trim() != LACT_GPU_ID {
                    return Err("未知のLACT返却記録を変更しません".to_string());
                }
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn attached(&self, backend: &dyn LifecycleBackend) -> Result<bool, String> {
        let list_out = backend.lact_cli(&["list"])?;
        Ok(lact_line_regex()
            .captures_iter(&list_out)
            .filter_map(|cap| cap.get(1))
            .any(|m| m.as_str().eq_ignore_ascii_case(LACT_GPU_ID)))
    }

    pub fn detach(&self, backend: &dyn LifecycleBackend) -> Result<bool, String> {
        let owned = self.owned()?;
        if !self.socket.exists() {
            return Ok(false);
        }
        if !self.attached(backend)? {
            return Ok(owned);
        }
        if !owned {
            if let Some(parent) = self.marker.parent() {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(|e| e.to_string())?;
            }
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.marker)
                .map_err(|e| e.to_string())?;
            fs::set_permissions(&self.marker, fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
            use std::io::Write;
            writeln!(f, "{LACT_GPU_ID}").map_err(|e| e.to_string())?;
        }
        let gpu_flag = format!("--gpu-id={LACT_GPU_ID}");
        let res = (|| -> Result<(), String> {
            backend.lact_cli(&[&gpu_flag, "detach"])?;
            if self.attached(backend)? {
                return Err("LACTがASRockの監視を解除していません".to_string());
            }
            Ok(())
        })();
        if let Err(err) = res {
            let _ = self.reattach(backend);
            return Err(err);
        }
        Ok(true)
    }

    pub fn reattach(&self, backend: &dyn LifecycleBackend) -> Result<(), String> {
        if !self.owned()? {
            return Ok(());
        }
        if !self.socket.exists() {
            eprintln!("win11-gpu: LACT停止中のため監視返却記録を保持します");
            return Ok(());
        }
        if !self.attached(backend)? {
            let gpu_flag = format!("--gpu-id={LACT_GPU_ID}");
            backend.lact_cli(&[&gpu_flag, "reattach"])?;
            if !self.attached(backend)? {
                return Err("LACTのASRock監視復帰を確認できません".to_string());
            }
        }
        fs::remove_file(&self.marker).map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub fn validate_xml(text: &str) -> Result<(), String> {
    let root = XmlElement::parse(text)?;
    if root.child_text("name").as_deref() != Some(DOMAIN)
        || root.child_text("uuid").as_deref() != Some(UUID)
    {
        return Err("対象 VM の識別子が異なります".to_string());
    }
    for action in ["on_poweroff", "on_reboot", "on_crash"] {
        let default = if action == "on_reboot" {
            "restart"
        } else {
            "destroy"
        };
        let actual = root
            .child_text(action)
            .unwrap_or_else(|| default.to_string());
        if actual != "destroy" {
            return Err(format!(
                "{action} は destroy にしてください。GPU をホストで初期化し直せません"
            ));
        }
    }

    let mut addresses = Vec::new();
    for devices in root
        .child_elements()
        .filter(|element| element.name == "devices")
    {
        for dev in devices.child_elements() {
            if dev.name == "hostdev" && dev.attr("type") == Some("pci") {
                let source_addr = dev
                    .find_child("source")
                    .and_then(|s| s.find_child("address"));
                if source_addr.is_none() || dev.attr("managed") != Some("yes") {
                    return Err("GPU は managed=yes にする必要があります".to_string());
                }
                let addr = source_addr.unwrap();
                let domain = addr.attr("domain").and_then(parse_int_auto);
                let bus = addr.attr("bus").and_then(parse_int_auto);
                let slot = addr.attr("slot").and_then(parse_int_auto);
                let func = addr.attr("function").and_then(parse_int_auto);
                let (Some(d), Some(b), Some(s), Some(f)) = (domain, bus, slot, func) else {
                    return Err("GPU の PCI アドレスが不正です".to_string());
                };
                addresses.push(format!("{d:04x}:{b:02x}:{s:02x}.{f:x}"));
            }
        }
    }

    if addresses.iter().any(|a| a == AUDIO) {
        return Err(
            "ASRock の音声は VM に渡しません (VM 停止時のバスリセットを止めるため)".to_string(),
        );
    }
    if addresses != [GPU] {
        return Err("ASRock の GPU 以外の PCI 割り当てがあります".to_string());
    }
    Ok(())
}

pub struct PathsConfig {
    pub sysfs: PathBuf,
    pub proc: PathBuf,
    pub dev: PathBuf,
    pub vm_used: PathBuf,
    pub prepared: PathBuf,
    pub lock: PathBuf,
    pub reboot: PathBuf,
    pub lact_marker: PathBuf,
    pub lact_socket: PathBuf,
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            sysfs: PathBuf::from("/sys"),
            proc: PathBuf::from("/proc"),
            dev: PathBuf::from("/dev"),
            vm_used: PathBuf::from(DEFAULT_VM_USED),
            prepared: PathBuf::from(DEFAULT_PREPARED),
            lock: PathBuf::from(DEFAULT_LOCK),
            reboot: PathBuf::from(DEFAULT_REBOOT),
            lact_marker: PathBuf::from(DEFAULT_LACT_MARKER),
            lact_socket: PathBuf::from(DEFAULT_LACT_SOCKET),
        }
    }
}

pub struct Controller<'a> {
    pub guard: String,
    pub release_strata_cmd: String,
    pub release_sd_cmd: String,
    pub paths: PathsConfig,
    pub backend: &'a dyn LifecycleBackend,
}

impl<'a> Controller<'a> {
    pub fn new(
        guard: impl Into<String>,
        release_strata_cmd: impl Into<String>,
        release_sd_cmd: impl Into<String>,
        paths: PathsConfig,
        backend: &'a dyn LifecycleBackend,
    ) -> Self {
        Self {
            guard: guard.into(),
            release_strata_cmd: release_strata_cmd.into(),
            release_sd_cmd: release_sd_cmd.into(),
            paths,
            backend,
        }
    }

    fn monitor(&self) -> LactMonitor {
        LactMonitor {
            marker: self.paths.lact_marker.clone(),
            socket: self.paths.lact_socket.clone(),
        }
    }

    fn device_path(&self, bdf: &str) -> PathBuf {
        self.paths.sysfs.join("bus/pci/devices").join(bdf)
    }

    pub fn drivers(&self) -> Result<BTreeMap<&'static str, Option<String>>, String> {
        let mut map = BTreeMap::new();
        for (bdf, _) in HOST_DRIVERS {
            map.insert(bdf, crate::pci_driver(&self.device_path(bdf))?);
        }
        Ok(map)
    }

    pub fn client_nodes(&self, include_kfd: bool) -> Result<BTreeMap<String, u64>, String> {
        let mut nodes = BTreeMap::new();
        for (bdf, _) in HOST_DRIVERS {
            let device = self.device_path(bdf);
            self.collect_nodes(&device.join("drm"), "dri", &mut nodes)?;
            self.collect_nodes(&device.join("vfio-dev"), "vfio/devices", &mut nodes)?;
            if let Some(cards) = optional_sysfs(fs::read_dir(device.join("sound")))? {
                for card in cards {
                    let card = card.map_err(|e| e.to_string())?;
                    if card.file_name().to_string_lossy().starts_with("card") {
                        self.collect_nodes(&card.path(), "snd", &mut nodes)?;
                    }
                }
            }
            let group = fs::canonicalize(device.join("iommu_group"))
                .map_err(|e| format!("{bdf}/iommu_group を特定できません: {e}"))?;
            if let Some(name) = group.file_name() {
                let vfio = self.paths.dev.join("vfio").join(name);
                if let Some(meta) = optional_sysfs(fs::metadata(&vfio))? {
                    nodes.insert(vfio.to_string_lossy().into_owned(), meta.rdev());
                }
            }
        }

        if include_kfd {
            let kfd = self.paths.dev.join("kfd");
            if let Some(meta) = optional_sysfs(fs::metadata(&kfd))? {
                nodes.insert(kfd.to_string_lossy().into_owned(), meta.rdev());
            }
        }
        Ok(nodes)
    }

    fn collect_nodes(
        &self,
        directory: &Path,
        dev_subdir: &str,
        nodes: &mut BTreeMap<String, u64>,
    ) -> Result<(), String> {
        let Some(entries) = optional_sysfs(fs::read_dir(directory))? else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            if dev_subdir == "snd" && name.to_string_lossy().starts_with("controlC") {
                continue;
            }
            let attr = entry.path().join("dev");
            if let Some(text) = optional_sysfs(fs::read_to_string(&attr))? {
                let rdev = parse_major_minor(&text)
                    .ok_or_else(|| format!("{} のデバイス番号が不正です", attr.display()))?;
                let node = self.paths.dev.join(dev_subdir).join(name);
                nodes.insert(node.to_string_lossy().into_owned(), rdev);
            }
        }
        Ok(())
    }

    pub fn ensure_idle(&self, include_kfd: bool) -> Result<(), String> {
        let nodes = self.client_nodes(include_kfd)?;
        let numbers: BTreeSet<u64> = nodes.values().copied().collect();
        let mut busy: BTreeSet<u64> = BTreeSet::new();

        let entries = fs::read_dir(&self.paths.proc).map_err(|e| e.to_string())?;
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let pid_str = entry.file_name().to_string_lossy().into_owned();
            if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = pid_str.parse::<u64>() else {
                continue;
            };
            let proc_dir = entry.path();

            let Some(fds) = proc_entry(fs::read_dir(proc_dir.join("fd")))? else {
                continue;
            };
            for fd in fds {
                let Some(fd) = proc_entry(fd)? else { continue };
                if let Some(meta) = proc_entry(fs::metadata(fd.path()))? {
                    let is_chr = (meta.mode() & libc::S_IFMT) == libc::S_IFCHR;
                    if is_chr && numbers.contains(&meta.rdev()) {
                        busy.insert(pid);
                    }
                }
            }
            let Some(maps) = proc_entry(fs::read(proc_dir.join("maps")))? else {
                continue;
            };
            for line in String::from_utf8_lossy(&maps).lines() {
                if let Some(mapped_path) = maps_path_field(line) {
                    let clean = mapped_path
                        .strip_suffix(" (deleted)")
                        .unwrap_or(mapped_path);
                    if nodes.contains_key(clean) {
                        busy.insert(pid);
                    }
                }
            }
        }

        if !busy.is_empty() {
            let mut names = Vec::new();
            let mut pids = Vec::new();
            for pid in &busy {
                pids.push(pid.to_string());
                if let Ok(comm) =
                    fs::read_to_string(self.paths.proc.join(pid.to_string()).join("comm"))
                {
                    let name = comm.trim().to_string();
                    if !name.is_empty() && !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
            let apps = if names.is_empty() {
                String::new()
            } else {
                format!(" ({})", names.join(", "))
            };
            return Err(format!(
                "ASRock GPU・音声・VFIO を使用中です{apps}。終了してから再試行してください。PID: {}",
                pids.join(", ")
            ));
        }
        Ok(())
    }

    pub fn chain(&self) -> Vec<PathBuf> {
        let mut list = Vec::new();
        let gpu_path = self.device_path(GPU);
        if let Ok(resolved) = fs::canonicalize(&gpu_path) {
            if let Some(parent) = resolved.parent() {
                for comp in parent.components() {
                    let s = comp.as_os_str().to_string_lossy();
                    if bdf_regex().is_match(&s) {
                        list.push(self.device_path(&s));
                    }
                }
            }
        }
        for (bdf, _) in HOST_DRIVERS {
            list.push(self.device_path(bdf));
        }
        list
    }

    pub fn pin_power(&self) -> Result<(), String> {
        for path in self.chain() {
            for (attr, val) in [("power/control", "on"), ("d3cold_allowed", "0")] {
                let target = path.join(attr);
                if target.exists() {
                    let cur = fs::read_to_string(&target).map_err(|e| e.to_string())?;
                    if cur.trim() != val {
                        self.backend.write_sysfs(&target, val)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn ensure_accessible(&self) -> Result<(), String> {
        for path in self.chain() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let config = path.join("config");
            let mut buf = [0u8; 2];
            let mut file = File::open(&config).map_err(|_| {
                format!("{name} の PCI 設定空間を読めません。ドライバーは変更しません")
            })?;
            let n = file.read(&mut buf).map_err(|_| {
                format!("{name} の PCI 設定空間を読めません。ドライバーは変更しません")
            })?;
            if n != 2 || buf == [0xff, 0xff] {
                return Err(format!(
                    "{name} が PCIe 上で応答しません。ドライバーは変更しません。ホストを完全に電源オフしてから起動し直してください"
                ));
            }
        }
        Ok(())
    }

    pub fn host_ready(&self) -> bool {
        if crate::pci_driver(&self.device_path(GPU))
            .ok()
            .flatten()
            .as_deref()
            != Some("amdgpu")
        {
            return false;
        }
        let Ok(entries) = fs::read_dir(self.device_path(GPU).join("drm")) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("renderD") && entry.path().join("dev").exists() {
                return true;
            }
        }
        false
    }

    pub fn state(&self, domain_state: Option<&str>) -> &'static str {
        if !self.device_path(GPU).exists() {
            return "missing";
        }
        if self.host_ready() {
            return "host";
        }
        if !matches!(domain_state, None | Some("shut off")) {
            return "vm";
        }
        if self.paths.vm_used.exists() {
            return "used";
        }
        "reserved"
    }

    pub fn preflight(&self) -> Result<(), String> {
        self.backend
            .hardware(&self.guard, "inspect", &self.paths.sysfs)?;
        let drivers = self.drivers()?;
        if drivers[AUDIO].as_deref() == Some("vfio-pci") {
            return Err(
                "ASRock の音声が vfio-pci のため、VM 停止時にバスリセットが掛かりホストが固まります。ホストを再起動して音声を pci-stub に予約してください"
                    .to_string(),
            );
        }
        let reserved = drivers[GPU].as_deref() == Some("vfio-pci")
            && matches!(drivers[AUDIO].as_deref(), Some("pci-stub") | None);
        let all_host = HOST_DRIVERS
            .iter()
            .all(|(bdf, want)| drivers[bdf].as_deref() == Some(*want));

        if !all_host && !reserved {
            return Err(format!("GPU・音声のドライバーが不整合です: {drivers:?}"));
        }
        if reserved && self.paths.vm_used.exists() {
            return Err(
                "Windows が使った ASRock GPU が、まだホストへ戻っていません。sudo win11-gpu restore で戻してから起動してください"
                    .to_string(),
            );
        }
        self.pin_power()?;
        self.ensure_accessible()?;
        if reserved {
            self.ensure_idle(false)?;
            return Ok(());
        }

        for (bdf, want) in HOST_DRIVERS {
            let dev = self.device_path(bdf);
            let override_val = fs::read_to_string(dev.join("driver_override"))
                .map_err(|e| format!("{bdf}/driver_override を読めません: {e}"))?
                .trim()
                .to_string();
            if !matches!(override_val.as_str(), "" | "(null)") && override_val != want {
                return Err(format!(
                    "{bdf} の driver_override がホスト用でないため中止します"
                ));
            }
        }

        self.backend
            .modprobe(&["pci_stub", "vfio-pci", "vfio_iommu_type1"])?;

        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.paths.prepared)
            .map_err(|e| format!("prepared マーカー作成に失敗: {e}"))?;

        let mut changing_drivers = false;
        let monitor = self.monitor();
        let res = (|| -> Result<(), String> {
            self.backend.release_sd(&self.release_sd_cmd)?;
            self.backend.release_strata(&self.release_strata_cmd)?;
            monitor.detach(self.backend)?;
            if !self.host_ready() {
                return Err("ASRock の描画ノードを特定できないため切り離しません".to_string());
            }
            let numbers: BTreeSet<u64> = self.client_nodes(true)?.into_values().collect();
            {
                let _guard_token = self
                    .backend
                    .block_device_opens(&self.paths.sysfs.join("fs/cgroup"), &numbers)?;
                self.ensure_idle(true)?;
                changing_drivers = true;
                for (bdf, target) in [(AUDIO, "pci-stub"), (GPU, "vfio-pci")] {
                    let dev = self.device_path(bdf);
                    self.backend
                        .write_sysfs(&dev.join("driver_override"), target)?;
                    self.backend.write_sysfs(&dev.join("driver/unbind"), bdf)?;
                    self.backend
                        .write_sysfs(&self.paths.sysfs.join("bus/pci/drivers_probe"), bdf)?;
                    if crate::pci_driver(&dev)?.as_deref() != Some(target) {
                        return Err(format!("{bdf} を {target} に切り替えられませんでした"));
                    }
                }
            }
            self.backend
                .hardware(&self.guard, "check", &self.paths.sysfs)?;
            Ok(())
        })();

        if let Err(err) = res {
            let rollback = if changing_drivers {
                self.restore()
            } else {
                let marker = remove_marker(&self.paths.prepared);
                let lact = monitor.reattach(self.backend);
                marker.and(lact)
            };
            return Err(match rollback {
                Ok(()) => err,
                Err(rollback_err) => format!("{err}。GPU の返却にも失敗しました: {rollback_err}"),
            });
        }
        Ok(())
    }

    pub fn restore(&self) -> Result<(), String> {
        self.backend
            .hardware(&self.guard, "identity", &self.paths.sysfs)?;
        let drivers = self.drivers()?;
        for (bdf, host_drv) in HOST_DRIVERS {
            let path = self.device_path(bdf);
            if !matches!(
                drivers[bdf].as_deref(),
                None | Some("vfio-pci") | Some("pci-stub")
            ) && drivers[bdf].as_deref() != Some(host_drv)
            {
                return Err(format!(
                    "予期しないドライバーのため変更しません: {bdf}: {:?}",
                    drivers[bdf]
                ));
            }
            let override_val = fs::read_to_string(path.join("driver_override"))
                .map_err(|e| format!("{bdf}/driver_override を読めません: {e}"))?
                .trim()
                .to_string();
            if !matches!(
                override_val.as_str(),
                "" | "(null)" | "vfio-pci" | "pci-stub"
            ) && override_val != host_drv
            {
                return Err(format!(
                    "予期しない driver_override のため変更しません: {bdf}"
                ));
            }
        }

        let all_host = HOST_DRIVERS
            .iter()
            .all(|(bdf, want)| drivers[bdf].as_deref() == Some(*want));
        if !all_host {
            self.ensure_idle(false)?;
            self.pin_power()?;
            self.ensure_accessible()?;
            self.backend.modprobe(&["amdgpu", "snd_hda_intel"])?;
            for (bdf, host_drv) in HOST_DRIVERS {
                self.backend
                    .write_sysfs(&self.device_path(bdf).join("driver_override"), host_drv)?;
            }
            for (bdf, _) in HOST_DRIVERS.iter().rev() {
                let path = self.device_path(bdf);
                if matches!(
                    crate::pci_driver(&path)?.as_deref(),
                    Some("vfio-pci" | "pci-stub")
                ) {
                    self.backend.write_sysfs(&path.join("driver/unbind"), bdf)?;
                }
            }
            for (bdf, host_drv) in HOST_DRIVERS {
                let path = self.device_path(bdf);
                if crate::pci_driver(&path)?.is_none() {
                    self.backend
                        .write_sysfs(&self.paths.sysfs.join("bus/pci/drivers_probe"), bdf)?;
                }
                if crate::pci_driver(&path)?.as_deref() != Some(host_drv) {
                    return Err(format!(
                        "ホストへの再接続に失敗しました: {bdf}。強制リセットはしません"
                    ));
                }
            }
        }

        let current = self.drivers()?;
        let still_host = HOST_DRIVERS
            .iter()
            .all(|(bdf, want)| current[bdf].as_deref() == Some(*want));
        if !still_host {
            return Err("ホストドライバーの復帰を確認できません".to_string());
        }
        if !self.host_ready() {
            return Err("amdgpu の描画デバイスがありません。追加のリセットはしません".to_string());
        }
        for (bdf, _) in HOST_DRIVERS {
            let path = self.device_path(bdf);
            let override_val = fs::read_to_string(path.join("driver_override"))
                .map_err(|e| format!("{bdf}/driver_override を読めません: {e}"))?
                .trim()
                .to_string();
            if !matches!(override_val.as_str(), "" | "(null)") {
                self.backend
                    .write_sysfs(&path.join("driver_override"), "")?;
            }
        }
        self.monitor().reattach(self.backend)?;
        remove_marker(&self.paths.prepared)?;
        remove_marker(&self.paths.vm_used)
    }
}

fn remove_marker(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{} を削除できません: {e}", path.display())),
    }
}

fn proc_entry<T>(result: io::Result<T>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        // Processes may exit or close an FD while /proc is being scanned.
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => Ok(None),
        Err(e) => Err(format!(
            "GPU 使用プロセスを検査できません。切り離しません: {e}"
        )),
    }
}

fn maps_path_field(line: &str) -> Option<&str> {
    let mut rest = line.trim_start();
    for _ in 0..5 {
        let idx = rest.find(char::is_whitespace)?;
        rest = rest[idx..].trim_start();
    }
    if rest.is_empty() {
        None
    } else {
        Some(rest)
    }
}

pub fn stopped_domain(backend: &dyn LifecycleBackend) -> Result<(), String> {
    let uuid = backend.virsh_readonly(&["domuuid", DOMAIN])?;
    let state = backend.virsh_readonly(&["domstate", DOMAIN])?;
    if uuid != UUID || state != "shut off" {
        return Err("対象 VM が停止中ではありません。GPU は変更しません".to_string());
    }
    Ok(())
}

pub fn wait_stopped(
    backend: &dyn LifecycleBackend,
    timeout: Duration,
    interval: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match stopped_domain(backend) {
            Ok(()) => return Ok(()),
            Err(err) => {
                if Instant::now() >= deadline {
                    return Err(err);
                }
            }
        }
        backend.sleep(interval);
    }
}

pub fn start_domain(
    backend: &dyn LifecycleBackend,
    attempts: usize,
    interval: Duration,
) -> Result<(), String> {
    for _ in 0..attempts {
        backend.sleep(interval);
        if backend.virsh_start()? {
            return Ok(());
        }
    }
    Err("Windows を起動し直せませんでした".to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuMode {
    Preflight,
    Return,
    Restore,
    Status,
}

impl GpuMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GpuMode::Preflight => "preflight",
            GpuMode::Return => "return",
            GpuMode::Restore => "restore",
            GpuMode::Status => "status",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuArgs {
    pub guard: String,
    pub release_strata: String,
    pub release_sd: String,
    pub mode: GpuMode,
}

pub fn parse_args(args: &[String]) -> Result<GpuArgs, (i32, String)> {
    let mut guard: Option<String> = None;
    let mut release_strata: Option<String> = None;
    let mut release_sd: Option<String> = None;
    let mut mode: Option<GpuMode> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "-h" | "--help" => {
                return Err((
                    0,
                    "使用方法: win11-gpu --guard PATH --release-strata PATH --release-sd PATH {preflight|return|restore|status}"
                        .to_string(),
                ));
            }
            "--guard" => {
                i += 1;
                guard = args.get(i).cloned();
            }
            _ if arg.starts_with("--guard=") => {
                guard = Some(arg.split_once('=').unwrap().1.to_string());
            }
            "--release-strata" => {
                i += 1;
                release_strata = args.get(i).cloned();
            }
            _ if arg.starts_with("--release-strata=") => {
                release_strata = Some(arg.split_once('=').unwrap().1.to_string());
            }
            "--release-sd" => {
                i += 1;
                release_sd = args.get(i).cloned();
            }
            _ if arg.starts_with("--release-sd=") => {
                release_sd = Some(arg.split_once('=').unwrap().1.to_string());
            }
            _ if arg.starts_with('-') => {
                return Err((2, format!("不明なオプション: {arg}")));
            }
            "preflight" | "return" | "restore" | "status" if mode.is_none() => {
                mode = Some(match arg.as_str() {
                    "preflight" => GpuMode::Preflight,
                    "return" => GpuMode::Return,
                    "restore" => GpuMode::Restore,
                    "status" => GpuMode::Status,
                    _ => unreachable!(),
                });
            }
            other => return Err((2, format!("不正な引数: {other}"))),
        }
        i += 1;
    }

    let (Some(guard), Some(release_strata), Some(release_sd), Some(mode)) =
        (guard, release_strata, release_sd, mode)
    else {
        return Err((
            2,
            "使用方法: win11-gpu --guard PATH --release-strata PATH --release-sd PATH {preflight|return|restore|status}"
                .to_string(),
        ));
    };

    Ok(GpuArgs {
        guard,
        release_strata,
        release_sd,
        mode,
    })
}

fn run_locked(
    parsed: &GpuArgs,
    paths: PathsConfig,
    backend: &dyn LifecycleBackend,
) -> Result<(), String> {
    let lock_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.lock)
        .map_err(|e| e.to_string())?;
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Err("2 GPU を使用するアプリを終了してから再試行してください".to_string());
        }
        return Err(err.to_string());
    }

    let controller = Controller::new(
        parsed.guard.clone(),
        parsed.release_strata.clone(),
        parsed.release_sd.clone(),
        paths,
        backend,
    );
    if parsed.mode == GpuMode::Preflight {
        let mut stdin_xml = String::new();
        std::io::stdin()
            .read_to_string(&mut stdin_xml)
            .map_err(|e| e.to_string())?;
        validate_xml(&stdin_xml)?;
        controller.preflight()?;
    } else {
        stopped_domain(backend)?;
        controller.restore()?;
    }
    eprintln!("win11-gpu: {} 完了", parsed.mode.as_str());
    Ok(())
}

fn return_after_stop(
    parsed: &GpuArgs,
    paths_fn: impl Fn() -> PathsConfig,
    backend: &dyn LifecycleBackend,
) -> Result<(), String> {
    let paths = paths_fn();
    let reboot_path = paths.reboot.clone();
    let restart = reboot_path.exists();
    let res = (|| -> Result<(), String> {
        if backend.host_stopping()? {
            eprintln!("win11-gpu: ホストの停止中のため、ASRock GPU は戻しません");
            return Ok(());
        }
        wait_stopped(backend, Duration::from_secs(60), Duration::from_secs(1))?;
        run_locked(parsed, paths, backend)?;
        if restart {
            eprintln!("win11-gpu: Windows の再起動のため、VM を起動し直します");
            start_domain(backend, 5, Duration::from_secs(3))?;
        }
        Ok(())
    })();
    remove_marker(&reboot_path)?;
    res
}

pub fn run(args: &[String]) -> i32 {
    let parsed = match parse_args(args) {
        Ok(p) => p,
        Err((code, msg)) => {
            if code == 0 {
                println!("{msg}");
            } else {
                eprintln!("{msg}");
            }
            return code;
        }
    };
    let backend = RealLifecycleBackend;

    if parsed.mode == GpuMode::Status {
        let dom_state = backend.virsh_readonly(&["domstate", DOMAIN]).ok();
        let ctrl = Controller::new(
            &parsed.guard,
            &parsed.release_strata,
            &parsed.release_sd,
            PathsConfig::default(),
            &backend,
        );
        let state = ctrl.state(dom_state.as_deref());
        let line = format!("{state}: {}", state_message(state));
        if state == "host" {
            println!("{line}");
            return 0;
        } else {
            eprintln!("{line}");
            return 1;
        }
    }

    if unsafe { libc::geteuid() } != 0 {
        eprintln!("win11-gpu: 全プロセスと GPU の検査には管理者権限が必要です");
        return 1;
    }

    let res = if parsed.mode == GpuMode::Return {
        return_after_stop(&parsed, PathsConfig::default, &backend)
    } else {
        run_locked(&parsed, PathsConfig::default(), &backend)
    };
    match res {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("win11-gpu: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::os::unix::fs::symlink;
    use std::rc::Rc;

    #[derive(Default)]
    struct MockBackend {
        sysfs_root: PathBuf,
        events: RefCell<Vec<(String, String)>>,
        hardware_calls: RefCell<Vec<String>>,
        hardware_err: RefCell<Option<String>>,
        modprobe_calls: RefCell<Vec<Vec<String>>>,
        fail_probe: RefCell<bool>,
        fail_gpu_vfio_probe: RefCell<bool>,
        fail_guard: RefCell<Option<String>>,
        guard_seen: RefCell<Option<(PathBuf, BTreeSet<u64>)>>,
        guard_held: Rc<Cell<bool>>,
        lact_attached: RefCell<bool>,
        lact_calls: RefCell<Vec<Vec<String>>>,
        lact_fail_detach: RefCell<bool>,
        strata_err: RefCell<Option<String>>,
        sd_err: RefCell<Option<String>>,
        strata_calls: RefCell<usize>,
        sd_calls: RefCell<usize>,
        virsh_answers: RefCell<VecDeque<Result<String, String>>>,
        virsh_start_results: RefCell<VecDeque<bool>>,
        host_stopping_val: RefCell<bool>,
        sleeps: RefCell<Vec<Duration>>,
    }

    impl MockBackend {
        fn new(sysfs_root: PathBuf) -> Self {
            Self {
                sysfs_root,
                lact_attached: RefCell::new(true),
                ..Default::default()
            }
        }
    }

    struct FlagGuard(Rc<Cell<bool>>);

    impl Drop for FlagGuard {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    impl LifecycleBackend for MockBackend {
        fn hardware(&self, _guard: &str, mode: &str, _sysfs: &Path) -> Result<(), String> {
            self.hardware_calls.borrow_mut().push(mode.to_string());
            if let Some(err) = &*self.hardware_err.borrow() {
                return Err(err.clone());
            }
            Ok(())
        }

        fn lact_cli(&self, args: &[&str]) -> Result<String, String> {
            let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            self.lact_calls.borrow_mut().push(owned);
            if args == ["list"] {
                let mut res = format!("0: 1002:747E-1043:060D-0000:06:00.0 (ASUS) [Dedicated]\n");
                if *self.lact_attached.borrow() {
                    res.push_str(&format!("1: {LACT_GPU_ID} (ASRock) [Dedicated]\n"));
                }
                return Ok(res);
            }
            if args.get(1) == Some(&"detach") {
                *self.lact_attached.borrow_mut() = false;
                if *self.lact_fail_detach.borrow() {
                    return Err("通信切断".to_string());
                }
            } else if args.get(1) == Some(&"reattach") {
                *self.lact_attached.borrow_mut() = true;
            }
            Ok(String::new())
        }

        fn modprobe(&self, modules: &[&str]) -> Result<(), String> {
            self.modprobe_calls
                .borrow_mut()
                .push(modules.iter().map(|s| (*s).to_string()).collect());
            Ok(())
        }

        fn release_strata(&self, _cmd: &str) -> Result<(), String> {
            *self.strata_calls.borrow_mut() += 1;
            if let Some(err) = &*self.strata_err.borrow() {
                return Err(err.clone());
            }
            Ok(())
        }

        fn release_sd(&self, _cmd: &str) -> Result<(), String> {
            *self.sd_calls.borrow_mut() += 1;
            if let Some(err) = &*self.sd_err.borrow() {
                return Err(err.clone());
            }
            Ok(())
        }

        fn write_sysfs(&self, path: &Path, value: &str) -> Result<(), String> {
            let rel = path
                .strip_prefix(&self.sysfs_root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned();
            self.events.borrow_mut().push((rel, value.to_string()));
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "unbind" {
                let target = self
                    .sysfs_root
                    .join("bus/pci/devices")
                    .join(value)
                    .join("driver_override");
                let reserved = matches!(
                    fs::read_to_string(target).unwrap().trim(),
                    "pci-stub" | "vfio-pci"
                );
                assert_eq!(
                    self.guard_held.get(),
                    reserved,
                    "open guard during {value} unbind"
                );
                bind_fake_driver(&self.sysfs_root, value, None);
            } else if name == "drivers_probe" {
                let dev = self.sysfs_root.join("bus/pci/devices").join(value);
                let ovr = fs::read_to_string(dev.join("driver_override"))
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if *self.fail_gpu_vfio_probe.borrow() && value == GPU && ovr == "vfio-pci" {
                    return Err("VFIO attach failed".to_string());
                }
                if !*self.fail_probe.borrow() {
                    bind_fake_driver(&self.sysfs_root, value, Some(&ovr));
                }
            } else {
                fs::write(path, format!("{value}\n")).map_err(|e| e.to_string())?;
            }
            Ok(())
        }

        fn block_device_opens(
            &self,
            cgroup: &Path,
            numbers: &BTreeSet<u64>,
        ) -> Result<Box<dyn DropToken>, String> {
            if let Some(err) = &*self.fail_guard.borrow() {
                return Err(err.clone());
            }
            *self.guard_seen.borrow_mut() = Some((cgroup.to_path_buf(), numbers.clone()));
            self.guard_held.set(true);
            Ok(Box::new(FlagGuard(self.guard_held.clone())))
        }

        fn virsh_readonly(&self, _args: &[&str]) -> Result<String, String> {
            self.virsh_answers
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok(String::new()))
        }

        fn virsh_start(&self) -> Result<bool, String> {
            Ok(self
                .virsh_start_results
                .borrow_mut()
                .pop_front()
                .unwrap_or(true))
        }

        fn host_stopping(&self) -> Result<bool, String> {
            Ok(*self.host_stopping_val.borrow())
        }

        fn sleep(&self, dur: Duration) {
            self.sleeps.borrow_mut().push(dur);
        }
    }

    fn bind_fake_driver(sysfs: &Path, bdf: &str, driver: Option<&str>) {
        let dev = sysfs.join("bus/pci/devices").join(bdf);
        let link = dev.join("driver");
        if fs::symlink_metadata(&link).is_ok() {
            let _ = fs::remove_file(&link);
        }
        if let Some(drv) = driver {
            let target = sysfs.join("bus/pci/drivers").join(drv);
            fs::create_dir_all(&target).unwrap();
            symlink(&target, &link).unwrap();
            if drv == "amdgpu" && bdf == GPU {
                let render = dev.join("drm/renderD129");
                fs::create_dir_all(&render).unwrap();
                fs::write(render.join("dev"), "1:3\n").unwrap();
            }
        }
    }

    struct SysFixture {
        _temp: tempfile::TempDir,
        paths: PathsConfig,
        backend: MockBackend,
    }

    impl SysFixture {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().unwrap();
            let root = temp.path();
            let sysfs = root.join("sys");
            let proc = root.join("proc");
            let dev = root.join("dev");
            fs::create_dir_all(&proc).unwrap();
            fs::create_dir_all(&dev).unwrap();

            let host = sysfs.join("bus/pci/devices/0000:06:00.0");
            fs::create_dir_all(&host).unwrap();
            bind_fake_driver(&sysfs, "0000:06:00.0", Some("amdgpu"));

            for (idx, (bdf, _)) in HOST_DRIVERS.iter().enumerate() {
                let path = sysfs.join("bus/pci/devices").join(bdf);
                fs::create_dir_all(path.join("power")).unwrap();
                let reserved = if *bdf == GPU { "vfio-pci" } else { "pci-stub" };
                fs::write(path.join("driver_override"), format!("{reserved}\n")).unwrap();
                fs::write(path.join("power/control"), "on\n").unwrap();
                fs::write(path.join("d3cold_allowed"), "0\n").unwrap();
                fs::write(path.join("config"), b"\x02\x10\x7e\x74").unwrap();
                let group = sysfs.join("kernel/iommu_groups/2");
                fs::create_dir_all(&group).unwrap();
                symlink(&group, path.join("iommu_group")).unwrap();
                if reserved == "vfio-pci" {
                    let vdev = path.join(format!("vfio-dev/vfio{idx}"));
                    fs::create_dir_all(&vdev).unwrap();
                    fs::write(vdev.join("dev"), format!("242:{idx}\n")).unwrap();
                }
                bind_fake_driver(&sysfs, bdf, Some(reserved));
            }

            let lact_socket = root.join("lactd.sock");
            fs::write(&lact_socket, b"").unwrap();

            let paths = PathsConfig {
                sysfs: sysfs.clone(),
                proc,
                dev,
                vm_used: root.join("vm.used"),
                prepared: root.join("prepared"),
                lock: root.join("win11-gpu.lock"),
                reboot: root.join("reboot.requested"),
                lact_marker: root.join("state/lact-detached"),
                lact_socket,
            };
            let backend = MockBackend::new(sysfs);
            Self {
                _temp: temp,
                paths,
                backend,
            }
        }

        fn ctrl(&self) -> Controller<'_> {
            Controller::new(
                "guard",
                "release-strata",
                "release-sd",
                PathsConfig {
                    sysfs: self.paths.sysfs.clone(),
                    proc: self.paths.proc.clone(),
                    dev: self.paths.dev.clone(),
                    vm_used: self.paths.vm_used.clone(),
                    prepared: self.paths.prepared.clone(),
                    lock: self.paths.lock.clone(),
                    reboot: self.paths.reboot.clone(),
                    lact_marker: self.paths.lact_marker.clone(),
                    lact_socket: self.paths.lact_socket.clone(),
                },
                &self.backend,
            )
        }

        fn set_host_drivers(&self) {
            for (bdf, drv) in HOST_DRIVERS {
                bind_fake_driver(&self.paths.sysfs, bdf, Some(drv));
                fs::write(
                    self.paths
                        .sysfs
                        .join("bus/pci/devices")
                        .join(bdf)
                        .join("driver_override"),
                    "(null)\n",
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn linux_gpu_assigned_after_audio_and_restored_on_failure() {
        let fix = SysFixture::new();
        fix.set_host_drivers();
        let ctrl = fix.ctrl();
        ctrl.preflight().unwrap();
        assert_eq!(ctrl.drivers().unwrap()[GPU].as_deref(), Some("vfio-pci"));
        assert_eq!(ctrl.drivers().unwrap()[AUDIO].as_deref(), Some("pci-stub"));
        assert!(fix.paths.prepared.is_file());
        let unbound: Vec<_> = fix
            .backend
            .events
            .borrow()
            .iter()
            .filter(|(p, _)| p.ends_with("unbind"))
            .map(|(_, v)| v.clone())
            .collect();
        assert_eq!(unbound, vec![AUDIO, GPU]);
        assert_eq!(
            *fix.backend.hardware_calls.borrow(),
            vec!["inspect".to_string(), "check".to_string()]
        );

        // Failed GPU probe rolls back both functions
        let fix2 = SysFixture::new();
        fix2.set_host_drivers();
        *fix2.backend.fail_gpu_vfio_probe.borrow_mut() = true;
        let ctrl2 = fix2.ctrl();
        assert!(ctrl2.preflight().is_err());
        assert_eq!(ctrl2.drivers().unwrap()[GPU].as_deref(), Some("amdgpu"));
        assert_eq!(
            ctrl2.drivers().unwrap()[AUDIO].as_deref(),
            Some("snd_hda_intel")
        );
        assert!(!fix2.paths.prepared.exists());
    }

    #[test]
    fn client_scan_checks_fd_maps_control_vs_pcm_and_kfd() {
        let fix = SysFixture::new();
        fix.set_host_drivers();
        let ctrl = fix.ctrl();
        let proc_dir = fix.paths.proc.join("123");
        fs::create_dir_all(proc_dir.join("fd")).unwrap();
        fs::write(proc_dir.join("comm"), "obsidian\n").unwrap();
        fs::write(
            proc_dir.join("maps"),
            format!(
                "0000-1000 rw-s 0000 00:01 1 {}/dri/renderD129\n",
                fix.paths.dev.display()
            ),
        )
        .unwrap();
        let err = ctrl.preflight().unwrap_err();
        assert!(err.contains("obsidian"));
        assert!(err.contains("PID: 123"));
        assert!(fix.backend.events.borrow().is_empty());

        // controlC* ignored while pcm* rejected
        let fix2 = SysFixture::new();
        fix2.set_host_drivers();
        let sound_ctl = fix2
            .paths
            .sysfs
            .join("bus/pci/devices")
            .join(AUDIO)
            .join("sound/card3/controlC3");
        fs::create_dir_all(&sound_ctl).unwrap();
        fs::write(sound_ctl.join("dev"), "1:5\n").unwrap();
        let proc2 = fix2.paths.proc.join("124");
        fs::create_dir_all(proc2.join("fd")).unwrap();
        symlink("/dev/zero", proc2.join("fd/4")).unwrap();
        fs::write(proc2.join("maps"), "").unwrap();
        let ctrl2 = fix2.ctrl();
        ctrl2.preflight().unwrap();
        assert!(fix2.paths.prepared.exists());
    }

    #[test]
    fn inconclusive_idle_or_driver_checks_refuse_handoff() {
        let fix = SysFixture::new();
        fix.set_host_drivers();
        let ctrl = fix.ctrl();
        let device = ctrl.device_path(GPU);
        let render = device.join("drm/renderD129/dev");
        fs::write(&render, "garbled").unwrap();
        assert!(ctrl.preflight().unwrap_err().contains("デバイス番号"));
        fs::write(&render, "1:3").unwrap();

        // A vanished FD is normal, but an uninspectable FD must abort.
        let proc = fix.paths.proc.join("123");
        fs::create_dir_all(proc.join("fd")).unwrap();
        fs::write(proc.join("maps"), "").unwrap();
        symlink("7", proc.join("fd/7")).unwrap();
        assert!(ctrl
            .preflight()
            .unwrap_err()
            .contains("プロセスを検査できません"));
        fs::remove_dir_all(proc).unwrap();

        fs::remove_file(device.join("driver_override")).unwrap();
        assert!(ctrl.preflight().unwrap_err().contains("driver_override"));
        assert!(fix.backend.events.borrow().is_empty());
        assert!(!fix.paths.prepared.exists());
        assert!(*fix.backend.lact_attached.borrow());
    }

    #[test]
    fn rejects_busy_kfd_mappings_pcm_handles_and_unavailable_device_guard() {
        let fix = SysFixture::new();
        fix.set_host_drivers();
        let ctrl = fix.ctrl();
        let proc = fix.paths.proc.join("100");
        fs::create_dir_all(proc.join("fd")).unwrap();
        let kfd = fix.paths.dev.join("kfd");
        symlink("/dev/null", &kfd).unwrap();
        fs::write(
            proc.join("maps"),
            format!("0-1 rw-s 0 00:01 1 {} (deleted)\n", kfd.display()),
        )
        .unwrap();
        assert!(ctrl.preflight().unwrap_err().contains("PID: 100"));
        fs::write(proc.join("maps"), "").unwrap();

        let pcm = ctrl.device_path(AUDIO).join("sound/card2/pcmC2D0p");
        fs::create_dir_all(&pcm).unwrap();
        fs::write(pcm.join("dev"), "1:5").unwrap();
        symlink("/dev/zero", proc.join("fd/3")).unwrap();
        assert!(ctrl.preflight().unwrap_err().contains("PID: 100"));
        fs::remove_file(proc.join("fd/3")).unwrap();
        *fix.backend.fail_guard.borrow_mut() = Some("guard failed".into());
        assert_eq!(ctrl.preflight().unwrap_err(), "guard failed");
        assert!(fix.backend.events.borrow().is_empty());
        assert!(*fix.backend.lact_attached.borrow());
    }

    #[test]
    fn rejects_used_or_mixed_reserved_devices_before_binding() {
        let fix = SysFixture::new();
        let ctrl = fix.ctrl();
        ctrl.preflight().unwrap();
        fs::write(&fix.paths.vm_used, "").unwrap();
        assert!(ctrl.preflight().is_err());
        fs::remove_file(&fix.paths.vm_used).unwrap();
        for bad_driver in ["vfio-pci", "snd_hda_intel"] {
            bind_fake_driver(&fix.paths.sysfs, AUDIO, Some(bad_driver));
            assert!(ctrl.preflight().is_err());
        }
        bind_fake_driver(&fix.paths.sysfs, AUDIO, None);
        let audio_driver = ctrl.device_path(AUDIO).join("driver");
        symlink("missing", &audio_driver).unwrap();
        assert!(ctrl.preflight().is_err());
        fs::remove_file(audio_driver).unwrap();
        ctrl.preflight().unwrap();
        assert!(fix.backend.events.borrow().is_empty());
        assert_eq!(*fix.backend.sd_calls.borrow(), 0);
        assert_eq!(*fix.backend.strata_calls.borrow(), 0);
    }

    #[test]
    fn busy_sd_preserves_other_clients_and_reports_its_reason() {
        let fix = SysFixture::new();
        fix.set_host_drivers();
        *fix.backend.sd_err.borrow_mut() = Some("生成中".into());
        assert_eq!(fix.ctrl().preflight().unwrap_err(), "生成中");
        assert_eq!(*fix.backend.strata_calls.borrow(), 0);
        assert!(fix.backend.lact_calls.borrow().is_empty());
        assert!(fix.backend.events.borrow().is_empty());
        assert!(!fix.paths.prepared.exists());
    }

    #[test]
    fn unresponsive_switch_or_gpu_never_writes_host_driver() {
        let fix = SysFixture::new();
        let devices_root = fix.paths.sysfs.join("devices/pci0000:00");
        let mut parent = devices_root.clone();
        for bdf in ["0000:00:03.1", "0000:09:00.0", "0000:0a:00.0"] {
            parent = parent.join(bdf);
            fs::create_dir_all(parent.join("power")).unwrap();
            fs::write(parent.join("power/control"), "auto\n").unwrap();
            fs::write(parent.join("d3cold_allowed"), "1\n").unwrap();
            fs::write(parent.join("config"), b"\x02\x10\x78\x14").unwrap();
            symlink(&parent, fix.paths.sysfs.join("bus/pci/devices").join(bdf)).unwrap();
        }
        for (bdf, _) in HOST_DRIVERS {
            let link = fix.paths.sysfs.join("bus/pci/devices").join(bdf);
            let target = parent.join(bdf);
            fs::rename(&link, &target).unwrap();
            symlink(&target, &link).unwrap();
        }
        fs::write(parent.parent().unwrap().join("config"), b"\xff\xff\xff\xff").unwrap();

        let err = fix.ctrl().restore().unwrap_err();
        assert!(err.contains("0000:09:00.0 が PCIe 上で応答しません"));
        assert!(fix
            .backend
            .events
            .borrow()
            .iter()
            .all(|(p, _)| !p.ends_with("unbind") && !p.ends_with("drivers_probe")));
    }

    #[test]
    fn lact_monitor_detach_reattach_and_edge_cases() {
        let fix = SysFixture::new();
        let mon = LactMonitor {
            marker: fix.paths.lact_marker.clone(),
            socket: fix.paths.lact_socket.clone(),
        };
        assert!(mon.detach(&fix.backend).unwrap());
        assert!(!*fix.backend.lact_attached.borrow());
        assert_eq!(fs::read_to_string(&mon.marker).unwrap().trim(), LACT_GPU_ID);
        mon.reattach(&fix.backend).unwrap();
        assert!(*fix.backend.lact_attached.borrow());
        assert!(!mon.marker.exists());

        // Unknown marker rejected
        fs::create_dir_all(mon.marker.parent().unwrap()).unwrap();
        fs::write(&mon.marker, "other GPU\n").unwrap();
        assert!(mon.detach(&fix.backend).unwrap_err().contains("未知"));

        // Stopped daemon keeps marker
        fs::write(&mon.marker, format!("{LACT_GPU_ID}\n")).unwrap();
        fs::remove_file(&mon.socket).unwrap();
        mon.reattach(&fix.backend).unwrap();
        assert!(mon.marker.exists());
    }

    const SAMPLE_WIN11_XML: &str = r#"<?xml version='1.0' encoding='utf-8'?>
<domain xmlns:ns0="http://libosinfo.org/xmlns/libvirt/domain/1.0" type="kvm">
  <name>win11</name>
  <uuid>62d7971a-cb77-4a47-9386-c6b1e4d3a3fb</uuid>
  <on_poweroff>destroy</on_poweroff>
  <on_reboot>destroy</on_reboot>
  <on_crash>destroy</on_crash>
  <devices>
    <hostdev mode="subsystem" type="pci" managed="yes">
      <driver name="vfio" />
      <source>
        <address domain="0x0000" bus="0x0b" slot="0x00" function="0x0" />
      </source>
      <address type="pci" domain="0x0000" bus="0x05" slot="0x00" function="0x0" multifunction="on" />
    </hostdev>
  </devices>
</domain>"#;

    #[test]
    fn validate_xml_checks_identity_on_reboot_default_and_hostdevs() {
        validate_xml(SAMPLE_WIN11_XML).unwrap();

        // Missing on_reboot defaults to restart -> must fail
        let no_reboot = SAMPLE_WIN11_XML.replace("<on_reboot>destroy</on_reboot>", "");
        assert!(validate_xml(&no_reboot).unwrap_err().contains("on_reboot"));

        // Function 0x1 audio rejected
        let with_audio = SAMPLE_WIN11_XML.replace(
            "</devices>",
            "<hostdev mode=\"subsystem\" type=\"pci\" managed=\"yes\"><source><address domain=\"0x0000\" bus=\"0x0b\" slot=\"0x00\" function=\"0x1\"/></source></hostdev></devices>",
        );
        assert!(validate_xml(&with_audio)
            .unwrap_err()
            .contains("音声は VM に渡しません"));
    }

    #[test]
    fn host_states_and_return_after_stop_ordering() {
        let fix = SysFixture::new();
        let ctrl = fix.ctrl();
        assert_eq!(ctrl.state(Some("shut off")), "reserved");
        assert_eq!(ctrl.state(None), "reserved");
        assert_eq!(ctrl.state(Some("running")), "vm");
        fs::write(&fix.paths.vm_used, b"").unwrap();
        assert_eq!(ctrl.state(Some("shut off")), "used");
        fix.set_host_drivers();
        assert_eq!(ctrl.state(Some("shut off")), "host");
        fs::remove_dir_all(fix.paths.sysfs.join("bus/pci/devices").join(GPU)).unwrap();
        assert_eq!(ctrl.state(Some("shut off")), "missing");

        // return_after_stop: guest reboot returns GPU and restarts VM, clearing marker
        let fix2 = SysFixture::new();
        fs::write(&fix2.paths.reboot, b"").unwrap();
        *fix2.backend.virsh_answers.borrow_mut() = VecDeque::from([
            Ok(UUID.to_string()),
            Ok("shut off".to_string()),
            Ok(UUID.to_string()),
            Ok("shut off".to_string()),
        ]);
        *fix2.backend.virsh_start_results.borrow_mut() = VecDeque::from([false, true]);
        let parsed = GpuArgs {
            guard: "guard".into(),
            release_strata: "strata".into(),
            release_sd: "sd".into(),
            mode: GpuMode::Return,
        };
        return_after_stop(
            &parsed,
            || PathsConfig {
                sysfs: fix2.paths.sysfs.clone(),
                proc: fix2.paths.proc.clone(),
                dev: fix2.paths.dev.clone(),
                vm_used: fix2.paths.vm_used.clone(),
                prepared: fix2.paths.prepared.clone(),
                lock: fix2.paths.lock.clone(),
                reboot: fix2.paths.reboot.clone(),
                lact_marker: fix2.paths.lact_marker.clone(),
                lact_socket: fix2.paths.lact_socket.clone(),
            },
            &fix2.backend,
        )
        .unwrap();
        assert!(!fix2.paths.reboot.exists());
        assert_eq!(
            fix2.ctrl().drivers().unwrap()[GPU].as_deref(),
            Some("amdgpu")
        );
        assert_eq!(fix2.backend.sleeps.borrow().len(), 2);
    }
}
