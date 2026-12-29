//! デュアル再生エンジン (非同期直列コーディネーター + Spotify Soloist WebSocket + ffmpeg/PipeWire PCM)。

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::config::{probe_local_audio_tags, AppPaths};
use crate::dsp::{DspProcessor, SharedDspParams};
use crate::protocol::{is_spotify_uri, is_url, is_ytdl_url, soloist_volume_percent, Track};
use crate::soloist_ws::{move_pid_streams_to_sink, PauseAction, SoloistManager};

const SAMPLE_RATE: f64 = 48_000.0;
const CHANNELS: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayState {
    Stopped,
    Playing,
    Paused,
}

impl PlayState {
    pub fn as_str(&self) -> &'static str {
        match self {
            PlayState::Stopped => "stopped",
            PlayState::Playing => "playing",
            PlayState::Paused => "paused",
        }
    }
}

#[derive(Clone, Debug)]
pub struct EngineSnapshot {
    pub state: PlayState,
    pub position_sec: f64,
    pub duration_sec: f64,
    pub seekable: bool,
    pub ended: bool,
    pub buffering: bool,
    pub error: Option<String>,
}

impl Default for EngineSnapshot {
    fn default() -> Self {
        Self {
            state: PlayState::Stopped,
            position_sec: 0.0,
            duration_sec: 0.0,
            seekable: false,
            ended: false,
            buffering: false,
            error: None,
        }
    }
}

struct FfmpegPipeline {
    input_spec: String,
    is_live: bool,
    duration_sec: f64,
    speed: f64,
    audio_device: String,
    cookies_from: String,
    dsp_params: SharedDspParams,
    stop_flag: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    state: Arc<Mutex<FfmpegProgress>>,
    pw_cat_pid: Arc<Mutex<Option<u32>>>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

#[derive(Default)]
struct FfmpegProgress {
    base_pos_sec: f64,
    samples_written: u64,
    last_error: Option<String>,
}

impl FfmpegPipeline {
    fn start(
        input_spec: String,
        is_live: bool,
        duration_sec: f64,
        offset_sec: f64,
        speed: f64,
        audio_device: String,
        cookies_from: String,
        dsp_params: SharedDspParams,
        initially_paused: bool,
    ) -> Result<Arc<Self>, String> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(initially_paused));
        let ended = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(FfmpegProgress {
            base_pos_sec: offset_sec.max(0.0),
            samples_written: 0,
            last_error: None,
        }));
        let pw_cat_pid = Arc::new(Mutex::new(None));

        let pipe = Arc::new(Self {
            input_spec,
            is_live,
            duration_sec,
            speed: speed.clamp(0.25, 4.0),
            audio_device,
            cookies_from,
            dsp_params,
            stop_flag,
            paused,
            ended,
            state,
            pw_cat_pid,
            worker: Mutex::new(None),
        });
        Self::spawn_worker(&pipe, offset_sec.max(0.0));
        Ok(pipe)
    }

    fn spawn_worker(pipe: &Arc<Self>, start_pos: f64) {
        let weak = Arc::clone(pipe);
        let handle = thread::spawn(move || {
            weak.run_loop(start_pos);
        });
        *pipe.worker.lock().unwrap() = Some(handle);
    }

    fn run_loop(&self, start_pos: f64) {
        let resolved_input = if is_ytdl_url(&self.input_spec) {
            match resolve_ytdlp_audio_url(&self.input_spec, &self.cookies_from) {
                Ok(u) => u,
                Err(e) => {
                    self.state.lock().unwrap().last_error = Some(e);
                    return;
                }
            }
        } else {
            self.input_spec.clone()
        };

        let mut ff_cmd = Command::new("ffmpeg");
        ff_cmd.args(["-v", "error", "-nostdin"]);
        if start_pos > 0.2 && !self.is_live {
            ff_cmd.args(["-ss", &format!("{start_pos:.3}")]);
        }
        ff_cmd.args(["-i", &resolved_input, "-vn"]);
        if (self.speed - 1.0).abs() > 0.02 {
            let filters = build_atempo_chain(self.speed);
            ff_cmd.args(["-af", &filters]);
        }
        ff_cmd.args([
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-ac",
            "2",
            "-ar",
            "48000",
            "pipe:1",
        ]);
        ff_cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut ff = match ff_cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.state.lock().unwrap().last_error = Some(format!("ffmpeg 起動失敗: {e}"));
                return;
            }
        };

        let mut pw_cmd = Command::new("pw-cat");
        pw_cmd.args([
            "--playback",
            "--raw",
            "--format",
            "f32",
            "--rate",
            "48000",
            "--channels",
            "2",
        ]);
        if !self.audio_device.trim().is_empty() && !self.audio_device.trim().eq_ignore_ascii_case("list") {
            pw_cmd.args(["--target", self.audio_device.trim()]);
        }
        pw_cmd
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut pw = match pw_cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = ff.kill();
                let _ = ff.wait();
                self.state.lock().unwrap().last_error = Some(format!("pw-cat 起動失敗: {e}"));
                return;
            }
        };
        *self.pw_cat_pid.lock().unwrap() = Some(pw.id());

        let mut ff_out = ff.stdout.take().unwrap();
        let mut pw_in = pw.stdin.take().unwrap();

        let mut processor = DspProcessor::new();
        let mut raw_buf = vec![0u8; 4096 * CHANNELS * 4];
        let mut f32_buf = vec![0.0_f32; 4096 * CHANNELS];
        let mut natural_eof = false;

        loop {
            if self.stop_flag.load(Ordering::SeqCst) {
                break;
            }
            while self.paused.load(Ordering::SeqCst) && !self.stop_flag.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(25));
            }
            if self.stop_flag.load(Ordering::SeqCst) {
                break;
            }

            let n = match read_exact_or_eof(&mut ff_out, &mut raw_buf) {
                Ok(0) => {
                    natural_eof = true;
                    break;
                }
                Ok(n) => n,
                Err(e) => {
                    self.state.lock().unwrap().last_error = Some(format!("PCM 読取エラー: {e}"));
                    break;
                }
            };
            let usable_bytes = n - (n % (CHANNELS * 4));
            if usable_bytes == 0 {
                continue;
            }
            let sample_count = usable_bytes / 4;
            for i in 0..sample_count {
                let b = [
                    raw_buf[i * 4],
                    raw_buf[i * 4 + 1],
                    raw_buf[i * 4 + 2],
                    raw_buf[i * 4 + 3],
                ];
                f32_buf[i] = f32::from_le_bytes(b);
            }

            {
                let p = self.dsp_params.lock().unwrap().clone();
                processor.sync(&p);
            }
            processor.process_stereo_f32(&mut f32_buf[..sample_count]);

            for (i, &s) in f32_buf[..sample_count].iter().enumerate() {
                raw_buf[i * 4..(i + 1) * 4].copy_from_slice(&s.to_le_bytes());
            }
            if pw_in.write_all(&raw_buf[..usable_bytes]).is_err() {
                break;
            }
            let frames = (sample_count / CHANNELS) as u64;
            let mut st = self.state.lock().unwrap();
            st.samples_written += frames;
        }

        drop(pw_in);
        let _ = ff.kill();
        let _ = ff.wait();
        if self.stop_flag.load(Ordering::SeqCst) {
            let _ = pw.kill();
        }
        let _ = pw.wait();
        *self.pw_cat_pid.lock().unwrap() = None;

        if natural_eof && !self.stop_flag.load(Ordering::SeqCst) {
            self.ended.store(true, Ordering::SeqCst);
        }
    }

    fn position_sec(&self) -> f64 {
        let st = self.state.lock().unwrap();
        let decoded = (st.samples_written as f64) / SAMPLE_RATE;
        st.base_pos_sec + decoded * self.speed
    }

    fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

fn read_exact_or_eof(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => return Ok(total),
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

fn build_atempo_chain(speed: f64) -> String {
    let mut s = speed.clamp(0.25, 4.0);
    let mut parts = Vec::new();
    while s > 2.0 {
        parts.push("atempo=2.0".to_string());
        s /= 2.0;
    }
    while s < 0.5 {
        parts.push("atempo=0.5".to_string());
        s *= 2.0;
    }
    parts.push(format!("atempo={s:.4}"));
    parts.join(",")
}

fn resolve_ytdlp_audio_url(url: &str, cookies_from: &str) -> Result<String, String> {
    let mut cmd = Command::new("yt-dlp");
    cmd.args(["-f", "bestaudio", "-g", "--no-playlist", "--no-warnings"]);
    if !cookies_from.trim().is_empty() {
        cmd.args(["--cookies-from-browser", cookies_from.trim()]);
    }
    cmd.arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("yt-dlp 実行失敗: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "yt-dlp でのURL解決に失敗しました".to_string()
        } else {
            stderr
        });
    }
    let resolved = String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .unwrap_or_default();
    if resolved.is_empty() {
        Err("yt-dlp から音声 URL が得られませんでした".to_string())
    } else {
        Ok(resolved)
    }
}

enum ActiveBackend {
    None,
    Soloist {
        track: Track,
        track_gen: u64,
    },
    Ffmpeg {
        track: Track,
        pipe: Arc<FfmpegPipeline>,
    },
}

struct PlayJob {
    gen: u64,
    track: Track,
    offset_sec: f64,
    cancel: Arc<AtomicBool>,
    ready_pair: Arc<(Mutex<bool>, Condvar)>,
}

struct EngineCore {
    paths: AppPaths,
    dsp_params: SharedDspParams,
    soloist: Arc<SoloistManager>,
    backend: Mutex<ActiveBackend>,
    last_error: Mutex<Option<String>>,
    selected_device: Mutex<String>,
    speed: Mutex<f64>,
    cookies_from: Mutex<String>,
    play_gen: AtomicU64,
    buffering: AtomicBool,
    pending_pause: Mutex<Option<(u64, bool)>>,
    inflight_cancel: Mutex<Option<(Arc<AtomicBool>, Arc<(Mutex<bool>, Condvar)>)>>,
}

impl EngineCore {
    fn close_aborted_backend(&self, backend: ActiveBackend) {
        match backend {
            ActiveBackend::None => {}
            ActiveBackend::Soloist { track_gen, .. } => {
                self.soloist.stop_playback_if_gen(track_gen);
            }
            ActiveBackend::Ffmpeg { pipe, .. } => pipe.stop(),
        }
    }

    fn execute_play_job(&self, job: PlayJob) {
        // Spotify → Spotify 切替時は Soloist プロセスを生かしたまま直接次の曲を再生する。
        let prev = std::mem::replace(&mut *self.backend.lock().unwrap(), ActiveBackend::None);
        match prev {
            ActiveBackend::None => {}
            ActiveBackend::Ffmpeg { pipe, .. } => pipe.stop(),
            ActiveBackend::Soloist { .. } => {
                if !is_spotify_uri(&job.track.path) {
                    self.soloist.stop_playback();
                }
            }
        }

        if job.cancel.load(Ordering::SeqCst) || self.play_gen.load(Ordering::SeqCst) != job.gen {
            return;
        }

        let dev = self.selected_device.lock().unwrap().clone();
        let speed = *self.speed.lock().unwrap();
        let cookies = self.cookies_from.lock().unwrap().clone();

        let started: Result<ActiveBackend, String> = if is_spotify_uri(&job.track.path) {
            let vol_pct = soloist_volume_percent(self.dsp_params.lock().unwrap().volume_db);
            let dur = if job.track.duration > 0 {
                job.track.duration as f64
            } else {
                0.0
            };
            let _ = &self.paths;
            self.soloist
                .play_track(
                    &job.track.path,
                    dur,
                    job.offset_sec,
                    vol_pct,
                    &dev,
                    Arc::clone(&job.cancel),
                    Arc::clone(&job.ready_pair),
                )
                .map(|track_gen| ActiveBackend::Soloist {
                    track: job.track.clone(),
                    track_gen,
                })
        } else {
            let mut dur = job.track.duration.max(0) as f64;
            if dur <= 0.0 && !is_url(&job.track.path) {
                if let Some(meta) = probe_local_audio_tags(&job.track.path) {
                    dur = meta.duration as f64;
                }
            }
            let init_paused = self
                .pending_pause
                .lock()
                .unwrap()
                .filter(|(g, _)| *g == job.gen)
                .map(|(_, p)| p)
                .unwrap_or(false);
            FfmpegPipeline::start(
                job.track.path.clone(),
                job.track.live,
                dur,
                job.offset_sec,
                speed,
                dev,
                cookies,
                Arc::clone(&self.dsp_params),
                init_paused,
            )
            .map(|pipe| ActiveBackend::Ffmpeg {
                track: job.track.clone(),
                pipe,
            })
        };

        if job.cancel.load(Ordering::SeqCst) || self.play_gen.load(Ordering::SeqCst) != job.gen {
            if let Ok(b) = started {
                self.close_aborted_backend(b);
            }
            return;
        }

        match started {
            Ok(new_backend) => {
                let wanted_pause = {
                    let mut b_guard = self.backend.lock().unwrap();
                    if self.play_gen.load(Ordering::SeqCst) != job.gen
                        || job.cancel.load(Ordering::SeqCst)
                    {
                        drop(b_guard);
                        self.close_aborted_backend(new_backend);
                        return;
                    }
                    *b_guard = new_backend;
                    self.buffering.store(false, Ordering::SeqCst);
                    let mut pp = self.pending_pause.lock().unwrap();
                    if pp.is_some_and(|(g, _)| g == job.gen) {
                        pp.take().map(|(_, p)| p)
                    } else {
                        None
                    }
                };

                if wanted_pause == Some(true) {
                    let soloist_gen = {
                        let b_guard = self.backend.lock().unwrap();
                        match &*b_guard {
                            ActiveBackend::Soloist { track_gen, .. } => Some(*track_gen),
                            ActiveBackend::Ffmpeg { pipe, .. } => {
                                pipe.paused.store(true, Ordering::SeqCst);
                                None
                            }
                            ActiveBackend::None => None,
                        }
                    };
                    if let Some(tg) = soloist_gen {
                        let _ = self.soloist.pause(tg, true);
                    }
                }
            }
            Err(e) => {
                if self.play_gen.load(Ordering::SeqCst) == job.gen
                    && !job.cancel.load(Ordering::SeqCst)
                {
                    *self.last_error.lock().unwrap() = Some(e);
                    self.buffering.store(false, Ordering::SeqCst);
                    *self.pending_pause.lock().unwrap() = None;
                }
            }
        }
    }
}

pub struct PlayerEngine {
    core: Arc<EngineCore>,
    job_tx: mpsc::Sender<PlayJob>,
}

impl PlayerEngine {
    pub fn new(
        paths: AppPaths,
        dsp_params: SharedDspParams,
        selected_device: String,
        speed: f64,
        cookies_from: String,
    ) -> Self {
        let soloist = SoloistManager::new(paths.clone());
        let core = Arc::new(EngineCore {
            paths,
            dsp_params,
            soloist,
            backend: Mutex::new(ActiveBackend::None),
            last_error: Mutex::new(None),
            selected_device: Mutex::new(selected_device),
            speed: Mutex::new(speed.clamp(0.25, 4.0)),
            cookies_from: Mutex::new(cookies_from),
            play_gen: AtomicU64::new(0),
            buffering: AtomicBool::new(false),
            pending_pause: Mutex::new(None),
            inflight_cancel: Mutex::new(None),
        });
        let (job_tx, job_rx) = mpsc::channel::<PlayJob>();
        let worker_core = Arc::clone(&core);
        thread::Builder::new()
            .name("player-coordinator".to_string())
            .spawn(move || {
                while let Ok(mut job) = job_rx.recv() {
                    while let Ok(newer) = job_rx.try_recv() {
                        job = newer;
                    }
                    worker_core.execute_play_job(job);
                }
            })
            .expect("failed to spawn player-coordinator thread");

        Self { core, job_tx }
    }

    pub fn play_track_async(&self, track: Track, offset_sec: f64) {
        let gen = self.core.play_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *self.core.last_error.lock().unwrap() = None;
        *self.core.pending_pause.lock().unwrap() = None;
        self.core.buffering.store(true, Ordering::SeqCst);

        let cancel = Arc::new(AtomicBool::new(false));
        let ready_pair = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let mut slot = self.core.inflight_cancel.lock().unwrap();
            if let Some((old_c, old_rp)) = slot.take() {
                old_c.store(true, Ordering::SeqCst);
                let (lk, cv) = &*old_rp;
                let _g = lk.lock().unwrap();
                cv.notify_all();
            }
            *slot = Some((Arc::clone(&cancel), Arc::clone(&ready_pair)));
        }

        let _ = self.job_tx.send(PlayJob {
            gen,
            track,
            offset_sec,
            cancel,
            ready_pair,
        });
    }

    pub fn stop(&self) {
        self.core.play_gen.fetch_add(1, Ordering::SeqCst);
        self.core.buffering.store(false, Ordering::SeqCst);
        *self.core.last_error.lock().unwrap() = None;
        *self.core.pending_pause.lock().unwrap() = None;
        if let Some((old_c, old_rp)) = self.core.inflight_cancel.lock().unwrap().take() {
            old_c.store(true, Ordering::SeqCst);
            let (lk, cv) = &*old_rp;
            let _g = lk.lock().unwrap();
            cv.notify_all();
        }
        let prev = std::mem::replace(&mut *self.core.backend.lock().unwrap(), ActiveBackend::None);
        match prev {
            ActiveBackend::None | ActiveBackend::Soloist { .. } => {
                self.core.soloist.stop_playback();
            }
            ActiveBackend::Ffmpeg { pipe, .. } => pipe.stop(),
        }
    }

    pub fn shutdown(&self) {
        self.stop();
        self.core.soloist.shutdown_now();
    }

    pub fn request_pause(&self, wanted: bool) -> Result<(), String> {
        let cur_gen = self.core.play_gen.load(Ordering::SeqCst);
        if self.core.buffering.load(Ordering::SeqCst) {
            *self.core.pending_pause.lock().unwrap() = Some((cur_gen, wanted));
            return Ok(());
        }
        let target = {
            let guard = self.core.backend.lock().unwrap();
            match &*guard {
                ActiveBackend::None => return Ok(()),
                ActiveBackend::Soloist { track, track_gen } => Some((track.clone(), *track_gen)),
                ActiveBackend::Ffmpeg { pipe, .. } => {
                    pipe.paused.store(wanted, Ordering::SeqCst);
                    return Ok(());
                }
            }
        };
        if let Some((track, track_gen)) = target {
            if let PauseAction::WakeFromHibernation { offset_sec } =
                self.core.soloist.pause(track_gen, wanted)?
            {
                self.play_track_async(track, offset_sec);
            }
        }
        Ok(())
    }

    /// 再生中・一時停止中・準備中ならトグルして `Ok(true)`、停止中なら `Ok(false)` を返す。
    pub fn request_toggle(&self) -> Result<bool, String> {
        let cur_gen = self.core.play_gen.load(Ordering::SeqCst);
        if self.core.buffering.load(Ordering::SeqCst) {
            let mut pp = self.core.pending_pause.lock().unwrap();
            let cur_wanted = pp
                .filter(|(g, _)| *g == cur_gen)
                .map(|(_, p)| p)
                .unwrap_or(false);
            *pp = Some((cur_gen, !cur_wanted));
            return Ok(true);
        }
        let target = {
            let guard = self.core.backend.lock().unwrap();
            match &*guard {
                ActiveBackend::None => return Ok(false),
                ActiveBackend::Soloist { track, track_gen } => Some((track.clone(), *track_gen)),
                ActiveBackend::Ffmpeg { pipe, .. } => {
                    let paused = pipe.paused.load(Ordering::SeqCst);
                    pipe.paused.store(!paused, Ordering::SeqCst);
                    return Ok(true);
                }
            }
        };
        if let Some((track, track_gen)) = target {
            let paused = self.core.soloist.snapshot(track_gen).paused;
            if let PauseAction::WakeFromHibernation { offset_sec } =
                self.core.soloist.pause(track_gen, !paused)?
            {
                self.play_track_async(track, offset_sec);
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub fn seek_to(&self, pos_sec: f64) -> Result<(), String> {
        let clamped = pos_sec.max(0.0);
        if self.core.buffering.load(Ordering::SeqCst) {
            return Err("再生準備中です".to_string());
        }
        let soloist_gen = {
            let guard = self.core.backend.lock().unwrap();
            match &*guard {
                ActiveBackend::None => return Err("再生中の曲がありません".to_string()),
                ActiveBackend::Soloist { track_gen, .. } => Some(*track_gen),
                ActiveBackend::Ffmpeg { track, pipe } => {
                    if track.live {
                        return Ok(());
                    }
                    let t_clone = track.clone();
                    let was_paused = pipe.paused.load(Ordering::SeqCst);
                    drop(guard);
                    self.play_track_async(t_clone, clamped);
                    if was_paused {
                        let _ = self.request_pause(true);
                    }
                    return Ok(());
                }
            }
        };
        if let Some(tg) = soloist_gen {
            self.core
                .soloist
                .seek_to(tg, Duration::from_secs_f64(clamped))?;
        }
        Ok(())
    }

    pub fn set_volume_db(&self, db: f64) {
        self.core.dsp_params.lock().unwrap().volume_db = db;
        let pct = soloist_volume_percent(db);
        let is_soloist = {
            let guard = self.core.backend.lock().unwrap();
            matches!(&*guard, ActiveBackend::Soloist { .. })
        };
        if is_soloist {
            let _ = self.core.soloist.set_volume(pct);
        }
    }

    pub fn set_mono(&self, mono: bool) {
        self.core.dsp_params.lock().unwrap().mono = mono;
    }

    pub fn set_eq(&self, eq: [f64; 10]) {
        self.core.dsp_params.lock().unwrap().eq_db = eq;
    }

    pub fn set_speed(&self, speed: f64) {
        *self.core.speed.lock().unwrap() = speed.clamp(0.25, 4.0);
    }

    pub fn set_cookies_from(&self, cookies: String) {
        *self.core.cookies_from.lock().unwrap() = cookies;
    }

    pub fn release_soloist(&self) {
        self.core.play_gen.fetch_add(1, Ordering::SeqCst);
        self.core.buffering.store(false, Ordering::SeqCst);
        *self.core.pending_pause.lock().unwrap() = None;
        if let Some((old_c, old_rp)) = self.core.inflight_cancel.lock().unwrap().take() {
            old_c.store(true, Ordering::SeqCst);
            let (lk, cv) = &*old_rp;
            let _g = lk.lock().unwrap();
            cv.notify_all();
        }
        let prev = {
            let mut guard = self.core.backend.lock().unwrap();
            if matches!(&*guard, ActiveBackend::Soloist { .. }) {
                Some(std::mem::replace(&mut *guard, ActiveBackend::None))
            } else {
                None
            }
        };
        drop(prev);
        self.core.soloist.release_session();
    }

    pub fn set_device(&self, dev: &str) -> Result<(), String> {
        *self.core.selected_device.lock().unwrap() = dev.to_string();
        enum DeviceTarget {
            None,
            Soloist,
            Ffmpeg(Option<u32>),
        }
        let target = {
            let guard = self.core.backend.lock().unwrap();
            match &*guard {
                ActiveBackend::None => DeviceTarget::None,
                ActiveBackend::Soloist { .. } => DeviceTarget::Soloist,
                ActiveBackend::Ffmpeg { pipe, .. } => DeviceTarget::Ffmpeg(*pipe.pw_cat_pid.lock().unwrap()),
            }
        };
        match target {
            DeviceTarget::None => Ok(()),
            DeviceTarget::Soloist => self.core.soloist.set_device(dev),
            DeviceTarget::Ffmpeg(Some(pid)) => move_pid_streams_to_sink(pid, dev),
            DeviceTarget::Ffmpeg(None) => Ok(()),
        }
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        let cur_gen = self.core.play_gen.load(Ordering::SeqCst);
        let buffering = self.core.buffering.load(Ordering::SeqCst);
        let pending_paused = self
            .core
            .pending_pause
            .lock()
            .unwrap()
            .filter(|(g, _)| *g == cur_gen)
            .map(|(_, p)| p);
        if buffering {
            return EngineSnapshot {
                state: if pending_paused == Some(true) {
                    PlayState::Paused
                } else {
                    PlayState::Playing
                },
                buffering: true,
                ..EngineSnapshot::default()
            };
        }

        let guard = self.core.backend.lock().unwrap();
        let last_err = self.core.last_error.lock().unwrap().clone();

        match &*guard {
            ActiveBackend::None => EngineSnapshot {
                error: last_err,
                ..EngineSnapshot::default()
            },
            ActiveBackend::Soloist { track, track_gen } => {
                let s = self.core.soloist.snapshot(*track_gen);
                let state = if s.error.is_some() || s.ended {
                    PlayState::Stopped
                } else if s.paused {
                    PlayState::Paused
                } else {
                    PlayState::Playing
                };
                EngineSnapshot {
                    state,
                    position_sec: s.position_sec,
                    duration_sec: if s.duration_sec > 0.0 {
                        s.duration_sec
                    } else {
                        track.duration.max(0) as f64
                    },
                    seekable: !track.live,
                    ended: s.ended,
                    buffering: false,
                    error: s.error,
                }
            }
            ActiveBackend::Ffmpeg { track, pipe } => {
                let err = pipe.state.lock().unwrap().last_error.clone();
                let ended = pipe.ended.load(Ordering::SeqCst);
                let paused = pipe.paused.load(Ordering::SeqCst);
                let state = if ended || err.is_some() {
                    PlayState::Stopped
                } else if paused {
                    PlayState::Paused
                } else {
                    PlayState::Playing
                };
                EngineSnapshot {
                    state,
                    position_sec: pipe.position_sec(),
                    duration_sec: pipe.duration_sec.max(track.duration.max(0) as f64),
                    seekable: !track.live,
                    ended,
                    buffering: false,
                    error: err,
                }
            }
        }
    }
}
