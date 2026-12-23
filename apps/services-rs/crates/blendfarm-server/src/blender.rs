use crate::protocol::{OutboundPacket, RenderPacketModel};
use crate::settings::{
    cpu_count, custom_versions, resolve_relative, ServerSettings, EXTRACT_DEPENDENCIES_PY, OS_NAME,
    PEEK_PY, RENDER_PY,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub const CONTINUE_TIMEOUT_MS: u64 = 10_000;
pub const USE_CONTINUATION: bool = true;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct BlenderRenderSettings {
    pub task_id: String,
    pub output: String,
    pub frame: i32,
    pub scene: String,
    pub camera: String,
    pub cores: i32,
    pub compute_unit: i32,
    pub denoiser: Option<String>,
    #[serde(rename = "FPS")]
    pub fps: i32,
    pub x: f64,
    pub x2: f64,
    pub y: f64,
    pub y2: f64,
    pub tile_width: i32,
    pub tile_height: i32,
    pub samples: i32,
    pub width: i32,
    pub height: i32,
    pub engine: i32,
    pub render_format: String,
    pub crop: bool,
    pub workaround: bool,
}

impl BlenderRenderSettings {
    pub fn from_packet(p: &RenderPacketModel) -> Self {
        let task_id = p
            .task_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(new_uuid_v4);
        Self {
            task_id,
            output: String::new(),
            frame: p.frame,
            scene: p.scene.clone().unwrap_or_default(),
            camera: p.camera.clone().unwrap_or_default(),
            cores: p.cores,
            compute_unit: p.render_type,
            denoiser: p.denoiser.clone(),
            fps: p.fps,
            x: p.x.to_f64(),
            x2: p.x2.to_f64(),
            y: p.y.to_f64(),
            y2: p.y2.to_f64(),
            tile_width: p.tile_width,
            tile_height: p.tile_height,
            samples: p.samples,
            width: p.width,
            height: p.height,
            engine: p.engine,
            render_format: p.render_format.clone().unwrap_or_default(),
            crop: p.crop,
            workaround: p.workaround,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PeekOutputJson {
    #[serde(default)]
    render_width: i32,
    #[serde(default)]
    render_height: i32,
    #[serde(default)]
    frame_start: i32,
    #[serde(default)]
    frame_end: i32,
    #[serde(default)]
    samples: i32,
    #[serde(default)]
    cameras: Vec<String>,
    #[serde(default)]
    selected_camera: Option<String>,
    #[serde(default)]
    scenes: Vec<String>,
    #[serde(default)]
    selected_scene: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlenderStatus {
    pub tiles_finish: i32,
    pub tiles_total: i32,
}

enum ProcessEvent {
    Line(String),
    Status(BlenderStatus),
    Success(String),
    Exception(String),
    AwaitingContinue,
    Eof,
}

pub fn parse_progress_line(line: &str) -> Option<BlenderStatus> {
    if !line.starts_with("Fra:") {
        return None;
    }
    if !line.contains("Time:") || !line.contains("Remaining:") {
        return None;
    }
    if let Some(r_pos) = line.find("Rendered") {
        let rest = &line[r_pos + "Rendered".len()..];
        if let Some(t_pos) = rest.find("Tiles") {
            let span = &rest[..t_pos];
            if let Some((a, b)) = span.split_once('/') {
                let finish = a.trim().parse::<i32>().ok()?;
                let total = b.trim().parse::<i32>().ok()?;
                return Some(BlenderStatus {
                    tiles_finish: finish,
                    tiles_total: total,
                });
            }
        }
    }
    if let Some(s_pos) = line.find("Sample") {
        let rest = &line[s_pos + "Sample".len()..];
        if let Some((a, b)) = rest.split_once('/') {
            let finish = a.trim().parse::<i32>().ok()?;
            let digits: String = b.chars().take_while(|c| c.is_ascii_digit()).collect();
            let total = digits.parse::<i32>().ok()?;
            return Some(BlenderStatus {
                tiles_finish: finish,
                tiles_total: total,
            });
        }
    }
    None
}

struct LiveProcess {
    version: String,
    file: PathBuf,
    file_id: i64,
    pid: u32,
    stdin: ChildStdin,
    rx: mpsc::Receiver<ProcessEvent>,
    alive: Arc<AtomicBool>,
    gen_id: u64,
}

impl LiveProcess {
    fn kill(&self) {
        self.alive.store(false, Ordering::SeqCst);
        unsafe {
            libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
        }
    }
}

pub struct BlenderManager {
    base_dir: PathBuf,
    blender_data: PathBuf,
    render_data: PathBuf,
    bypass_script_update: bool,
    busy: AtomicBool,
    render_lock: Mutex<()>,
    continuation: Mutex<Option<LiveProcess>>,
    active_pid: Mutex<Option<u32>>,
    continue_gen: Arc<AtomicU64>,
}

impl BlenderManager {
    pub fn new(base_dir: PathBuf, settings: &ServerSettings) -> Self {
        Self {
            blender_data: resolve_relative(&base_dir, &settings.blender_data),
            render_data: resolve_relative(&base_dir, &settings.render_data),
            base_dir,
            bypass_script_update: settings.bypass_script_update,
            busy: AtomicBool::new(false),
            render_lock: Mutex::new(()),
            continuation: Mutex::new(None),
            active_pid: Mutex::new(None),
            continue_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn version_dir(&self, version: &str) -> PathBuf {
        self.blender_data.join(format!("{version}-{OS_NAME}"))
    }

    pub fn version_executable(&self, version: &str) -> PathBuf {
        self.version_dir(version).join("blender")
    }

    pub fn is_version_available(&self, version: &str) -> bool {
        let dir = self.version_dir(version);
        dir.is_dir() && self.version_executable(version).exists()
    }

    pub fn try_prepare(&self, version: &str) -> Result<(), String> {
        if self.is_version_available(version) {
            return Ok(());
        }
        let customs = custom_versions(&self.base_dir);
        if customs.iter().any(|v| v == version) {
            return Err(format!("Custom version missing: {version}"));
        }
        Err(format!(
            "Blender version '{version}' is not installed in {}",
            self.blender_data.display()
        ))
    }

    fn ensure_script(&self, name: &str, content: &str) -> Result<PathBuf, String> {
        let path = self.blender_data.join(name);
        let needs_write = if !path.exists() {
            true
        } else if self.bypass_script_update {
            false
        } else {
            fs::read_to_string(&path).map(|s| s != content).unwrap_or(true)
        };
        if needs_write {
            fs::create_dir_all(&self.blender_data)
                .map_err(|e| format!("failed to create {}: {e}", self.blender_data.display()))?;
            fs::write(&path, content)
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        }
        Ok(path)
    }

    pub fn render_script_path(&self) -> Result<PathBuf, String> {
        self.ensure_script("render.py", RENDER_PY)
    }

    pub fn peek_script_path(&self) -> Result<PathBuf, String> {
        self.ensure_script("peek.py", PEEK_PY)
    }

    #[allow(dead_code)]
    pub fn extract_dependencies_script_path(&self) -> Result<PathBuf, String> {
        self.ensure_script("rewrite.py", EXTRACT_DEPENDENCIES_PY)
    }

    pub fn cancel(&self) {
        if let Some(pid) = self.active_pid.lock().unwrap().take() {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        if let Some(proc_info) = self.continuation.lock().unwrap().take() {
            proc_info.kill();
        }
    }

    pub fn peek(&self, version: &str, file: &Path) -> Result<OutboundPacket, String> {
        let exe = self.version_executable(version);
        let script = self.peek_script_path()?;
        let abs_file = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
        let output = Command::new(&exe)
            .arg("--factory-startup")
            .arg("-noaudio")
            .arg("-b")
            .arg(&abs_file)
            .arg("-P")
            .arg(&script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("failed to run blender: {e}"))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut results = Vec::new();
        let mut exceptions = Vec::new();
        for line in stdout.lines() {
            if let Some(rest) = line.strip_prefix("EXCEPTION:") {
                exceptions.push(rest.to_string());
            } else if let Some(rest) = line.strip_prefix("SUCCESS:") {
                results.push(rest.to_string());
            }
        }
        if !exceptions.is_empty() {
            return Err(format!("Failed: {}", exceptions.join(", ")));
        }
        let first = results
            .first()
            .ok_or_else(|| "Exception extracting Blender info".to_string())?;
        let parsed: PeekOutputJson = serde_json::from_str(first)
            .map_err(|e| format!("failed to parse peek output: {e}"))?;
        Ok(OutboundPacket::PeekResp {
            cameras: parsed.cameras,
            frame_end: parsed.frame_end,
            frame_start: parsed.frame_start,
            message: None,
            render_height: parsed.render_height,
            render_width: parsed.render_width,
            request_id: None,
            response_id: None,
            samples: parsed.samples,
            scenes: parsed.scenes,
            selected_camera: parsed.selected_camera,
            selected_scene: parsed.selected_scene,
            success: true,
        })
    }

    pub fn finalize_settings(&self, batch: &mut [BlenderRenderSettings]) {
        let default_cores = cpu_count();
        for s in batch.iter_mut() {
            if s.cores <= 0 {
                s.cores = default_cores;
            }
            s.cores = s.cores.min(default_cores);
            match s.compute_unit {
                0 => {
                    if s.tile_width <= 0 {
                        s.tile_width = 16;
                    }
                    if s.tile_height <= 0 {
                        s.tile_height = 16;
                    }
                }
                1 | 2 => {
                    if s.tile_width <= 0 {
                        s.tile_width = 64;
                    }
                    if s.tile_height <= 0 {
                        s.tile_height = 64;
                    }
                }
                3 | 4 | 6 => {
                    if s.tile_width <= 0 {
                        s.tile_width = 256;
                    }
                    if s.tile_height <= 0 {
                        s.tile_height = 256;
                    }
                }
                _ => {}
            }
            if s.task_id.is_empty() {
                s.task_id = new_uuid_v4();
            }
            if s.output.is_empty() {
                let p = self.render_data.join(&s.task_id);
                s.output = p.to_string_lossy().into_owned();
            } else {
                let p = PathBuf::from(&s.output);
                let abs = if p.is_absolute() {
                    p
                } else {
                    self.base_dir.join(p)
                };
                s.output = abs.to_string_lossy().into_owned();
            }
        }
    }

    pub fn find_output(output_prefix: &str) -> Option<PathBuf> {
        let p = Path::new(output_prefix);
        let dir = p.parent()?;
        let target_stem = p.file_name()?.to_str()?;
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if stem == target_stem {
                        return Some(path);
                    }
                }
            }
        }
        None
    }

    pub fn render_batch<FStatus, FDone, FErr, FLog>(
        &self,
        version: &str,
        file: &Path,
        file_id: i64,
        batch: &mut [BlenderRenderSettings],
        mut on_status: FStatus,
        mut on_complete_task: FDone,
        mut on_exception: FErr,
        mut on_output: FLog,
    ) -> Result<Vec<PathBuf>, String>
    where
        FStatus: FnMut(BlenderStatus),
        FDone: FnMut(&str),
        FErr: FnMut(&str),
        FLog: FnMut(&str),
    {
        let _guard = self.render_lock.lock().unwrap();
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err("Currently already rendering".to_string());
        }

        let result = self.render_batch_inner(
            version,
            file,
            file_id,
            batch,
            &mut on_status,
            &mut on_complete_task,
            &mut on_exception,
            &mut on_output,
        );

        self.busy.store(false, Ordering::SeqCst);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn render_batch_inner(
        &self,
        version: &str,
        file: &Path,
        file_id: i64,
        batch: &mut [BlenderRenderSettings],
        on_status: &mut dyn FnMut(BlenderStatus),
        on_complete_task: &mut dyn FnMut(&str),
        on_exception: &mut dyn FnMut(&str),
        on_output: &mut dyn FnMut(&str),
    ) -> Result<Vec<PathBuf>, String> {
        fs::create_dir_all(&self.render_data)
            .map_err(|e| format!("failed to create render dir: {e}"))?;
        self.finalize_settings(batch);

        let json_data = serde_json::to_string(batch)
            .map_err(|e| format!("Failed to serialize settings: {e}"))?;
        let temp_path = self.base_dir.join(new_uuid_v4());
        fs::write(&temp_path, &json_data)
            .map_err(|e| format!("failed to write batch json: {e}"))?;

        struct TempCleanup(PathBuf);
        impl Drop for TempCleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _cleanup = TempCleanup(temp_path.clone());

        let abs_file = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());

        let existing = self.continuation.lock().unwrap().take();
        let mut live = match existing {
            Some(p)
                if p.alive.load(Ordering::SeqCst)
                    && p.version == version
                    && p.file == abs_file
                    && p.file_id == file_id =>
            {
                self.continue_gen.fetch_add(1, Ordering::SeqCst);
                let mut p = p;
                let line = format!("{}\n", temp_path.display());
                if p.stdin.write_all(line.as_bytes()).is_ok() && p.stdin.flush().is_ok() {
                    p
                } else {
                    p.kill();
                    self.spawn_blender_process(version, &abs_file, file_id, &temp_path)?
                }
            }
            Some(p) => {
                p.kill();
                self.spawn_blender_process(version, &abs_file, file_id, &temp_path)?
            }
            None => self.spawn_blender_process(version, &abs_file, file_id, &temp_path)?,
        };

        *self.active_pid.lock().unwrap() = Some(live.pid);

        let mut awaited_continue = false;
        while let Ok(ev) = live.rx.recv() {
            match ev {
                ProcessEvent::Line(l) => on_output(&l),
                ProcessEvent::Status(st) => on_status(st),
                ProcessEvent::Success(id) => on_complete_task(&id),
                ProcessEvent::Exception(err) => on_exception(&err),
                ProcessEvent::AwaitingContinue => {
                    awaited_continue = true;
                    break;
                }
                ProcessEvent::Eof => break,
            }
        }

        *self.active_pid.lock().unwrap() = None;

        if awaited_continue && USE_CONTINUATION && live.alive.load(Ordering::SeqCst) {
            let gen = self.continue_gen.fetch_add(1, Ordering::SeqCst) + 1;
            live.gen_id = gen;
            let pid = live.pid;
            let alive = Arc::clone(&live.alive);
            let cont_gen = Arc::clone(&self.continue_gen);
            *self.continuation.lock().unwrap() = Some(live);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(CONTINUE_TIMEOUT_MS));
                if cont_gen.load(Ordering::SeqCst) == gen && alive.load(Ordering::SeqCst) {
                    alive.store(false, Ordering::SeqCst);
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGKILL);
                    }
                }
            });
        } else {
            live.kill();
        }

        let files = batch
            .iter()
            .filter_map(|s| Self::find_output(&s.output))
            .collect();
        Ok(files)
    }

    fn spawn_blender_process(
        &self,
        version: &str,
        abs_file: &Path,
        file_id: i64,
        json_path: &Path,
    ) -> Result<LiveProcess, String> {
        let exe = self.version_executable(version);
        let script = self.render_script_path()?;
        let cont_flag = if USE_CONTINUATION { "True" } else { "False" };
        let mut child = Command::new(&exe)
            .arg("--factory-startup")
            .arg("-noaudio")
            .arg("-b")
            .arg(abs_file)
            .arg("-P")
            .arg(&script)
            .arg("--")
            .arg(json_path)
            .arg(cont_flag)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("failed to spawn blender ({}): {e}", exe.display()))?;

        let pid = child.id();
        let stdin = child.stdin.take().ok_or("missing child stdin")?;
        let stdout = child.stdout.take().ok_or("missing child stdout")?;
        let (tx, rx) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let alive_bg = Arc::clone(&alive);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if let Some(st) = parse_progress_line(trimmed) {
                            let _ = tx.send(ProcessEvent::Status(st));
                        } else if let Some(rest) = trimmed.strip_prefix("EXCEPTION:") {
                            let _ = tx.send(ProcessEvent::Exception(rest.to_string()));
                        } else if let Some(rest) = trimmed.strip_prefix("SUCCESS:") {
                            let _ = tx.send(ProcessEvent::Success(rest.to_string()));
                        } else if trimmed.starts_with("AWAITING CONTINUE:") {
                            let _ = tx.send(ProcessEvent::AwaitingContinue);
                        }
                        let _ = tx.send(ProcessEvent::Line(trimmed.to_string()));
                    }
                }
            }
            let _ = child.wait();
            alive_bg.store(false, Ordering::SeqCst);
            let _ = tx.send(ProcessEvent::Eof);
        });

        let _ = Instant::now();
        Ok(LiveProcess {
            version: version.to_string(),
            file: abs_file.to_path_buf(),
            file_id,
            pid,
            stdin,
            rx,
            alive,
            gen_id: 0,
        })
    }
}

pub fn new_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_exact_mut(4) {
        let mut r = rand_u32();
        chunk.copy_from_slice(&r.to_le_bytes());
        r = r.wrapping_add(1);
        let _ = r;
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn rand_u32() -> u32 {
    use std::fs::File;
    use std::io::Read;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Ok(mut f) = File::open("/dev/urandom") {
        let mut b = [0u8; 4];
        if f.read_exact(&mut b).is_ok() {
            return u32::from_le_bytes(b);
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    ((nanos ^ c.wrapping_mul(0x9e37_79b9_7f4a_7c15)) >> 16) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_blender_tiles_and_samples() {
        let tiles = "Fra:1 Mem:42.00M | Time:00:01.20 | Remaining:00:05.00 | Rendered 3/16 Tiles";
        assert_eq!(
            parse_progress_line(tiles),
            Some(BlenderStatus {
                tiles_finish: 3,
                tiles_total: 16
            })
        );
        let samples =
            "Fra:1 Mem:42.00M | Time:00:01.20 | Remaining:00:05.00 | Sample 12/128, Path Tracing";
        assert_eq!(
            parse_progress_line(samples),
            Some(BlenderStatus {
                tiles_finish: 12,
                tiles_total: 128
            })
        );
    }
}
