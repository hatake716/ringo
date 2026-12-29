//! cliamp ヘッドレス音楽デーモン (GUI IPC API 1 + CLI V2 + MPRIS2)。

mod catalog;
mod config;
mod dsp;
mod mpris;
mod player;
mod protocol;
mod soloist_ws;
mod spotify;

use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rand::Rng;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use config::{
    add_tracks_to_local_playlist, append_history, delete_local_playlist, load_history,
    remove_track_from_local_playlist, AppPaths, DaemonConfig, SpotifyImports,
};
use dsp::{DspParams, SharedDspParams};
use mpris::{serve_mpris, MprisCommand, MprisSharedSnapshot};
use player::{PlayState, PlayerEngine};
use protocol::{
    err_response, find_eq_preset, is_url, is_ytdl_url, needs_auth_response, ALL_COMMANDS,
    EQ_PRESETS, GUI_IPC_API, MAX_LEGACY_REQUEST_BYTES, MAX_V2_FRAME_BYTES, RepeatMode, Source,
    SPEED_MAX, SPEED_MIN, Track, VOLUME_MAX_DB, VOLUME_MIN_DB,
};
use soloist_ws::{check_soloist_paths, list_audio_devices};
use spotify::SpotifyClient;

struct QueueState {
    tracks: Vec<Track>,
    queue_indices: Vec<usize>,
    index: isize,
    gen: i64,
    epoch: u64,
    source: Option<Source>,
}

impl Default for QueueState {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            queue_indices: Vec::new(),
            index: -1,
            gen: 1,
            epoch: 1,
            source: None,
        }
    }
}

impl QueueState {
    fn current_track(&self) -> Option<Track> {
        if self.index < 0 {
            return None;
        }
        self.tracks.get(self.index as usize).cloned()
    }

    fn queue_pos(&self, idx: usize) -> i64 {
        self.queue_indices
            .iter()
            .position(|&x| x == idx)
            .map(|p| (p + 1) as i64)
            .unwrap_or(0)
    }

    fn bump_gen(&mut self) {
        self.gen += 1;
    }

    fn replace_all(&mut self, tracks: Vec<Track>, start_idx: usize, source: Option<Source>) {
        self.tracks = tracks;
        self.queue_indices.clear();
        self.index = if self.tracks.is_empty() {
            -1
        } else {
            start_idx.min(self.tracks.len() - 1) as isize
        };
        self.source = source;
        self.epoch += 1;
        self.bump_gen();
    }

    fn remove_at(&mut self, idx: usize) {
        self.tracks.remove(idx);
        self.queue_indices.retain(|&q| q != idx);
        for q in &mut self.queue_indices {
            if *q > idx {
                *q -= 1;
            }
        }
        if self.tracks.is_empty() {
            self.index = -1;
        } else if self.index as usize == idx {
            if idx >= self.tracks.len() {
                self.index = self.tracks.len() as isize - 1;
            }
        } else if self.index as usize > idx {
            self.index -= 1;
        }
        self.bump_gen();
    }

    fn add_now(&mut self, incoming: Vec<Track>) -> usize {
        let insert_at = if self.index >= 0 && (self.index as usize) < self.tracks.len() {
            self.index as usize + 1
        } else {
            self.tracks.len()
        };
        let count = incoming.len();
        for q in &mut self.queue_indices {
            if *q >= insert_at {
                *q += count;
            }
        }
        self.tracks.splice(insert_at..insert_at, incoming);
        self.index = insert_at as isize;
        self.bump_gen();
        insert_at
    }

    fn add_end(&mut self, incoming: Vec<Track>, select_first: bool) -> usize {
        let start = self.tracks.len();
        self.tracks.extend(incoming);
        if select_first && !self.tracks.is_empty() {
            self.index = start as isize;
        }
        self.bump_gen();
        start
    }

    fn play_next(&mut self, incoming: Vec<Track>) -> usize {
        let insert_at = if self.index >= 0 && (self.index as usize) < self.tracks.len() {
            self.index as usize + 1
        } else {
            self.tracks.len()
        };
        let count = incoming.len();
        for q in &mut self.queue_indices {
            if *q >= insert_at {
                *q += count;
            }
        }
        self.tracks.splice(insert_at..insert_at, incoming);
        self.bump_gen();
        insert_at
    }

    fn move_queue_to(&mut self, from_1based_or_0: usize, to: usize) -> bool {
        if from_1based_or_0 >= self.queue_indices.len() || to >= self.queue_indices.len() {
            return false;
        }
        let item = self.queue_indices.remove(from_1based_or_0);
        self.queue_indices.insert(to, item);
        self.bump_gen();
        true
    }

    fn compute_up_next(&self, repeat: RepeatMode, shuffle: bool) -> Vec<usize> {
        if shuffle || self.tracks.is_empty() || self.index < 0 {
            return Vec::new();
        }
        let idx = self.index as usize;
        let queued: std::collections::HashSet<usize> = self.queue_indices.iter().copied().collect();
        let mut out = Vec::new();
        for i in (idx + 1)..self.tracks.len() {
            if !queued.contains(&i) {
                out.push(i);
                if out.len() >= 200 {
                    return out;
                }
            }
        }
        if repeat == RepeatMode::All {
            for i in 0..idx {
                if !queued.contains(&i) {
                    out.push(i);
                    if out.len() >= 200 {
                        break;
                    }
                }
            }
        }
        out
    }
}

struct DaemonState {
    paths: AppPaths,
    config: Mutex<DaemonConfig>,
    imports: Mutex<SpotifyImports>,
    queue: Mutex<QueueState>,
    engine: PlayerEngine,
    spotify: SpotifyClient,
    soloist_enabled: bool,
    mpris_snap: Arc<Mutex<MprisSharedSnapshot>>,
}

impl DaemonState {
    fn new(paths: AppPaths, initial_provider: Option<&str>) -> Arc<Self> {
        let mut cfg = DaemonConfig::load(&paths);
        if let Some(p) = initial_provider {
            if !p.trim().is_empty() {
                cfg.provider = p.trim().to_string();
            }
        }
        let dsp_params: SharedDspParams = Arc::new(Mutex::new(DspParams {
            volume_db: cfg.volume,
            mono: cfg.mono,
            eq_db: cfg.eq,
        }));
        let imports = SpotifyImports::load(&paths);
        let spotify = SpotifyClient::new(paths.clone(), &cfg.spotify_client_id);
        let engine = PlayerEngine::new(
            paths.clone(),
            Arc::clone(&dsp_params),
            cfg.audio_device.clone(),
            cfg.speed,
            cfg.ytmusic_cookies_from.clone(),
        );
        let soloist_enabled = env::var("CLIAMP_SPOTIFY_SOLOIST")
            .ok()
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        Arc::new(Self {
            paths,
            config: Mutex::new(cfg),
            imports: Mutex::new(imports),
            queue: Mutex::new(QueueState::default()),
            engine,
            spotify,
            soloist_enabled,
            mpris_snap: Arc::new(Mutex::new(MprisSharedSnapshot::default())),
        })
    }

    fn sync_mpris_snapshot(&self) {
        let eng = self.engine.snapshot();
        let cfg = self.config.lock().unwrap().clone();
        let q = self.queue.lock().unwrap();
        let track = q.current_track();
        let total = q.tracks.len();
        drop(q);

        let snap = MprisSharedSnapshot::from_values(
            eng.state.as_str(),
            track,
            eng.position_sec,
            eng.duration_sec,
            cfg.volume,
            cfg.shuffle,
            cfg.repeat,
            cfg.speed,
            total,
            eng.seekable,
        );
        *self.mpris_snap.lock().unwrap() = snap;
    }

    fn status_json(&self) -> Value {
        let eng = self.engine.snapshot();
        let cfg = self.config.lock().unwrap().clone();
        let q = self.queue.lock().unwrap();
        let cur = q.current_track();

        let mut obj = serde_json::Map::new();
        obj.insert("ok".into(), Value::Bool(true));
        obj.insert("api".into(), json!(GUI_IPC_API));
        obj.insert("state".into(), Value::String(eng.state.as_str().into()));
        obj.insert("buffering".into(), Value::Bool(eng.buffering));
        obj.insert("volume".into(), json!(cfg.volume));
        obj.insert("index".into(), json!(q.index));
        if !q.tracks.is_empty() {
            obj.insert("total".into(), json!(q.tracks.len()));
        }
        obj.insert("shuffle".into(), Value::Bool(cfg.shuffle));
        obj.insert(
            "repeat".into(),
            Value::String(cfg.repeat.as_api_str().into()),
        );
        obj.insert("mono".into(), Value::Bool(cfg.mono));
        obj.insert("speed".into(), json!(cfg.speed));
        obj.insert("eq_preset".into(), Value::String(cfg.eq_preset));
        obj.insert("eq".into(), json!(cfg.eq));
        obj.insert("gen".into(), json!(q.gen));
        obj.insert("visualizer".into(), Value::String(cfg.visualizer));
        obj.insert("theme".into(), json!({ "name": cfg.theme }));
        if !cfg.audio_device.is_empty() {
            obj.insert("device".into(), Value::String(cfg.audio_device));
        }
        if !q.queue_indices.is_empty() {
            obj.insert("queue".into(), json!(q.queue_indices));
        }
        if let Some(ref src) = q.source {
            if !src.is_empty() {
                obj.insert("source".into(), json!(src));
            }
        }
        if let Some(tr) = cur {
            let dur = if eng.duration_sec > 0.0 {
                eng.duration_sec
            } else {
                tr.duration.max(0) as f64
            };
            obj.insert("track".into(), json!(tr));
            obj.insert("position".into(), json!(eng.position_sec));
            if dur > 0.0 {
                obj.insert("duration".into(), json!(dur));
            }
            if eng.seekable {
                obj.insert("seekable".into(), Value::Bool(true));
            }
        } else {
            obj.insert("position".into(), json!(0.0));
        }
        if let Some(err) = eng.error {
            obj.insert("playback_error".into(), Value::String(err));
        }
        Value::Object(obj)
    }

    fn integrations_status_json(&self) -> Value {
        let cfg = self.config.lock().unwrap().clone();
        let soloist_dir = self.paths.soloist_session_dir();
        let binary_installed = self.paths.data_dir.join("soloist").join("soloist").is_file();
        let has_api_key = soloist_dir.join("credentials").join("api_key").is_file();
        let paired = soloist_dir.join("paired").is_file();
        let ready = check_soloist_paths(&self.paths).is_ok();
        json!({
            "ok": true,
            "spotify": self.spotify.status(),
            "soloist": {
                "enabled": self.soloist_enabled,
                "binary_installed": binary_installed,
                "has_api_key": has_api_key,
                "paired": paired,
                "ready": ready,
            },
            "ytmusic": {
                "cookies_from": cfg.ytmusic_cookies_from,
            },
        })
    }

    fn play_index_internal(&self, idx: usize) -> Result<(), String> {
        let track = {
            let mut q = self.queue.lock().unwrap();
            if idx >= q.tracks.len() {
                return Err("index out of range".to_string());
            }
            q.index = idx as isize;
            let imports = self.imports.lock().unwrap();
            imports.restore_track(q.tracks[idx].clone())
        };
        let imports = self.imports.lock().unwrap();
        let _ = append_history(&self.paths, &imports, &track);
        drop(imports);
        self.engine.play_track_async(track, 0.0);
        self.sync_mpris_snapshot();
        Ok(())
    }

    fn advance_track(&self, forward: bool, auto_advance: bool) -> Result<(), String> {
        let next_idx = {
            let mut q = self.queue.lock().unwrap();
            if q.tracks.is_empty() {
                self.engine.stop();
                return Ok(());
            }
            let repeat = self.config.lock().unwrap().repeat;
            let shuffle = self.config.lock().unwrap().shuffle;

            if auto_advance && repeat == RepeatMode::One && q.index >= 0 {
                Some(q.index as usize)
            } else if forward && !q.queue_indices.is_empty() {
                Some(q.queue_indices.remove(0))
            } else if shuffle && q.tracks.len() > 1 {
                let mut rng = rand::thread_rng();
                let mut cand = rng.gen_range(0..q.tracks.len());
                if cand as isize == q.index {
                    cand = (cand + 1) % q.tracks.len();
                }
                Some(cand)
            } else if forward {
                let cur = if q.index < 0 { 0 } else { q.index as usize + 1 };
                if cur < q.tracks.len() {
                    Some(cur)
                } else if repeat == RepeatMode::All {
                    Some(0)
                } else {
                    None
                }
            } else if q.index > 0 {
                Some(q.index as usize - 1)
            } else if repeat == RepeatMode::All {
                Some(q.tracks.len() - 1)
            } else {
                Some(0)
            }
        };

        if let Some(idx) = next_idx {
            self.play_index_internal(idx)
        } else {
            self.engine.stop();
            self.sync_mpris_snapshot();
            Ok(())
        }
    }

    fn handle_legacy_request(&self, req: protocol::LegacyRequest) -> Value {
        let cmd = req.cmd.trim().to_ascii_lowercase();
        if cmd.is_empty() {
            return err_response("cmd is required");
        }

        match cmd.as_str() {
            "capabilities" => {
                let preset_names: Vec<&str> = EQ_PRESETS.iter().map(|(n, _)| *n).collect();
                json!({
                    "ok": true,
                    "api": GUI_IPC_API,
                    "commands": ALL_COMMANDS,
                    "eq_presets": preset_names,
                })
            }
            "status" => self.status_json(),
            "playlist" => {
                let (repeat, shuffle) = {
                    let cfg = self.config.lock().unwrap();
                    (cfg.repeat, cfg.shuffle)
                };
                let q = self.queue.lock().unwrap();
                let tracks: Vec<Track> = q
                    .tracks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let mut c = t.clone();
                        c.queued = q.queue_pos(i);
                        c
                    })
                    .collect();
                let up_next = q.compute_up_next(repeat, shuffle);
                let mut obj = serde_json::Map::new();
                obj.insert("ok".into(), Value::Bool(true));
                obj.insert("api".into(), json!(GUI_IPC_API));
                obj.insert("tracks".into(), json!(tracks));
                obj.insert("total".into(), json!(tracks.len()));
                obj.insert("index".into(), json!(q.index));
                obj.insert("gen".into(), json!(q.gen));
                if !q.queue_indices.is_empty() {
                    obj.insert("queue".into(), json!(q.queue_indices));
                }
                if !up_next.is_empty() {
                    obj.insert("up_next".into(), json!(up_next));
                }
                if let Some(ref src) = q.source {
                    if !src.is_empty() {
                        obj.insert("source".into(), json!(src));
                    }
                }
                Value::Object(obj)
            }
            "play" => {
                let snap = self.engine.snapshot();
                if snap.buffering || snap.state == PlayState::Paused {
                    match self.engine.request_pause(false) {
                        Ok(()) => {
                            self.sync_mpris_snapshot();
                            json!({ "ok": true })
                        }
                        Err(e) => err_response(e),
                    }
                } else if snap.state == PlayState::Stopped {
                    let target = {
                        let q = self.queue.lock().unwrap();
                        if q.tracks.is_empty() {
                            None
                        } else if q.index >= 0 && (q.index as usize) < q.tracks.len() {
                            Some(q.index as usize)
                        } else {
                            Some(0)
                        }
                    };
                    match target {
                        Some(idx) => match self.play_index_internal(idx) {
                            Ok(()) => json!({ "ok": true }),
                            Err(e) => err_response(e),
                        },
                        None => json!({ "ok": true }),
                    }
                } else {
                    json!({ "ok": true })
                }
            }
            "pause" => {
                let snap = self.engine.snapshot();
                if snap.buffering || snap.state == PlayState::Playing {
                    if let Err(e) = self.engine.request_pause(true) {
                        return err_response(e);
                    }
                }
                self.sync_mpris_snapshot();
                json!({ "ok": true })
            }
            "toggle" => {
                match self.engine.request_toggle() {
                    Ok(true) => {}
                    Ok(false) => {
                        let idx = {
                            let q = self.queue.lock().unwrap();
                            if q.tracks.is_empty() {
                                None
                            } else if q.index >= 0 && (q.index as usize) < q.tracks.len() {
                                Some(q.index as usize)
                            } else {
                                Some(0)
                            }
                        };
                        if let Some(i) = idx {
                            if let Err(e) = self.play_index_internal(i) {
                                return err_response(e);
                            }
                        }
                    }
                    Err(e) => return err_response(e),
                }
                self.sync_mpris_snapshot();
                json!({ "ok": true })
            }
            "stop" => {
                self.engine.stop();
                self.sync_mpris_snapshot();
                json!({ "ok": true })
            }
            "next" => match self.advance_track(true, false) {
                Ok(()) => json!({ "ok": true }),
                Err(e) => err_response(e),
            },
            "prev" => match self.advance_track(false, false) {
                Ok(()) => json!({ "ok": true }),
                Err(e) => err_response(e),
            },
            "seek" => {
                let delta = req.value.unwrap_or(0.0);
                let cur = self.engine.snapshot().position_sec;
                match self.engine.seek_to((cur + delta).max(0.0)) {
                    Ok(()) => {
                        self.sync_mpris_snapshot();
                        json!({ "ok": true })
                    }
                    Err(e) => err_response(e),
                }
            }
            "seek_to" => {
                let pos = req.value.unwrap_or(0.0).max(0.0);
                match self.engine.seek_to(pos) {
                    Ok(()) => {
                        self.sync_mpris_snapshot();
                        json!({ "ok": true })
                    }
                    Err(e) => err_response(e),
                }
            }
            "volume" => {
                let mut cfg = self.config.lock().unwrap();
                let next = req
                    .value
                    .map(|v| v.clamp(VOLUME_MIN_DB, VOLUME_MAX_DB))
                    .unwrap_or(cfg.volume);
                cfg.volume = next;
                let _ = cfg.save(&self.paths);
                drop(cfg);
                self.engine.set_volume_db(next);
                self.sync_mpris_snapshot();
                json!({ "ok": true, "volume": next })
            }
            "shuffle" => {
                let mut cfg = self.config.lock().unwrap();
                let explicit = req
                    .name
                    .as_deref()
                    .or(req.mode.as_deref())
                    .or(req.sub.as_deref())
                    .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                        "on" | "true" | "1" => Some(true),
                        "off" | "false" | "0" => Some(false),
                        _ => None,
                    })
                    .or_else(|| req.value.map(|v| v != 0.0));
                cfg.shuffle = explicit.unwrap_or(!cfg.shuffle);
                let s = cfg.shuffle;
                let _ = cfg.save(&self.paths);
                drop(cfg);
                self.sync_mpris_snapshot();
                json!({ "ok": true, "shuffle": s })
            }
            "repeat" => {
                let mut cfg = self.config.lock().unwrap();
                let wanted = req
                    .mode
                    .as_deref()
                    .or(req.name.as_deref())
                    .or(req.sub.as_deref())
                    .and_then(RepeatMode::parse_str);
                cfg.repeat = wanted.unwrap_or_else(|| cfg.repeat.cycle());
                let rep = cfg.repeat.as_api_str();
                let _ = cfg.save(&self.paths);
                drop(cfg);
                self.sync_mpris_snapshot();
                json!({ "ok": true, "repeat": rep })
            }
            "mono" => {
                let mut cfg = self.config.lock().unwrap();
                cfg.mono = req.value.map(|v| v != 0.0).unwrap_or(!cfg.mono);
                let mono = cfg.mono;
                let _ = cfg.save(&self.paths);
                drop(cfg);
                self.engine.set_mono(mono);
                json!({ "ok": true, "mono": mono })
            }
            "speed" => {
                let mut cfg = self.config.lock().unwrap();
                let next = req
                    .value
                    .map(|v| v.clamp(SPEED_MIN, SPEED_MAX))
                    .unwrap_or(cfg.speed);
                cfg.speed = next;
                let _ = cfg.save(&self.paths);
                drop(cfg);
                self.engine.set_speed(next);
                self.sync_mpris_snapshot();
                json!({ "ok": true, "speed": next })
            }
            "eq" => {
                let mut cfg = self.config.lock().unwrap();
                if let Some(sub) = req.sub.as_deref() {
                    if sub.eq_ignore_ascii_case("flat") {
                        cfg.eq = [0.0; 10];
                        cfg.eq_preset = "Flat".into();
                    }
                }
                if let Some(preset_name) = req.name.as_deref().filter(|s| !s.trim().is_empty()) {
                    if let Some((canonical, bands)) = find_eq_preset(preset_name) {
                        cfg.eq_preset = canonical.into();
                        cfg.eq = bands;
                    } else if preset_name.eq_ignore_ascii_case("custom") {
                        cfg.eq_preset = "Custom".into();
                    }
                } else if let (Some(band), Some(val)) = (req.band, req.value) {
                    if !(0..10).contains(&band) {
                        return err_response("EQ band out of range");
                    }
                    cfg.eq[band as usize] = val.clamp(-12.0, 12.0);
                    cfg.eq_preset = "Custom".into();
                }
                let eq = cfg.eq;
                let eq_preset = cfg.eq_preset.clone();
                let _ = cfg.save(&self.paths);
                drop(cfg);
                self.engine.set_eq(eq);
                json!({ "ok": true, "eq_preset": eq_preset, "eq": eq })
            }
            "bands" => json!({ "ok": true, "bands": vec![0.0_f64; 10] }),
            "theme" => {
                let mut cfg = self.config.lock().unwrap();
                if let Some(n) = req.name.as_deref().filter(|s| !s.trim().is_empty()) {
                    cfg.theme = n.trim().to_string();
                    let _ = cfg.save(&self.paths);
                }
                json!({ "ok": true, "theme": { "name": cfg.theme } })
            }
            "vis" => {
                let mut cfg = self.config.lock().unwrap();
                if let Some(n) = req.name.as_deref().filter(|s| !s.trim().is_empty()) {
                    cfg.visualizer = n.trim().to_string();
                }
                json!({ "ok": true, "visualizer": cfg.visualizer })
            }
            "device" => {
                let target_opt = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("list"));
                if let Some(name) = target_opt {
                    let target = name.to_string();
                    if let Err(e) = self.engine.set_device(&target) {
                        return err_response(e);
                    }
                    let mut cfg = self.config.lock().unwrap();
                    cfg.audio_device = target.clone();
                    let _ = cfg.save(&self.paths);
                    json!({ "ok": true, "device": target })
                } else {
                    let selected = self.config.lock().unwrap().audio_device.clone();
                    match list_audio_devices(&selected) {
                        Ok(devices) => json!({ "ok": true, "devices": devices }),
                        Err(e) => err_response(e),
                    }
                }
            }
            "play_index" => {
                let Some(idx_i) = req.index else {
                    return err_response("play_index requires an index");
                };
                if idx_i < 0 {
                    return err_response("index out of range");
                }
                let idx = idx_i as usize;
                {
                    let q = self.queue.lock().unwrap();
                    if idx >= q.tracks.len() {
                        return err_response("index out of range");
                    }
                    if let Some(ref want) = req.path {
                        if !want.is_empty() && q.tracks[idx].path != *want {
                            return err_response("stale");
                        }
                    }
                }
                match self.play_index_internal(idx) {
                    Ok(()) => json!({ "ok": true }),
                    Err(e) => err_response(e),
                }
            }
            "load" | "queue" => {
                let target = req
                    .path
                    .or(req.playlist)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if target.is_empty() {
                    return err_response("path is required");
                }
                let tr = prepare_incoming_track(Track {
                    path: target,
                    ..Default::default()
                });
                let is_now = cmd == "load";
                let play_idx = {
                    let mut q = self.queue.lock().unwrap();
                    if is_now {
                        q.add_now(vec![tr])
                    } else {
                        q.add_end(vec![tr], self.engine.snapshot().state == PlayState::Stopped)
                    }
                };
                if is_now || self.engine.snapshot().state == PlayState::Stopped {
                    if let Err(e) = self.play_index_internal(play_idx) {
                        return err_response(e);
                    }
                }
                let q = self.queue.lock().unwrap();
                json!({ "ok": true, "total": q.tracks.len(), "gen": q.gen })
            }
            "replace" => {
                let tracks_raw = req.tracks.unwrap_or_default();
                if tracks_raw.is_empty() {
                    return err_response("replace requires non-empty tracks");
                }
                let mut normalized = Vec::with_capacity(tracks_raw.len());
                for (i, t) in tracks_raw.into_iter().enumerate() {
                    if t.path.trim().is_empty() {
                        return err_response(format!("track {i} has no path"));
                    }
                    normalized.push(prepare_incoming_track(t));
                }
                let start = req.index.unwrap_or(0).max(0) as usize;
                let source = req.source;
                let (actual_idx, total, gen_val) = {
                    let mut q = self.queue.lock().unwrap();
                    q.replace_all(normalized, start, source);
                    (q.index.max(0) as usize, q.tracks.len(), q.gen)
                };
                if let Err(e) = self.play_index_internal(actual_idx) {
                    return err_response(e);
                }
                json!({ "ok": true, "total": total, "gen": gen_val })
            }
            "enqueue" => {
                let tracks_raw = req.tracks.unwrap_or_default();
                if tracks_raw.is_empty() {
                    return err_response("enqueue requires non-empty tracks");
                }
                let mut normalized = Vec::with_capacity(tracks_raw.len());
                for (i, t) in tracks_raw.into_iter().enumerate() {
                    if t.path.trim().is_empty() {
                        return err_response(format!("track {i} has no path"));
                    }
                    normalized.push(prepare_incoming_track(t));
                }
                let mode = req
                    .mode
                    .as_deref()
                    .unwrap_or("next")
                    .trim()
                    .to_ascii_lowercase();
                let eng = self.engine.snapshot();
                let idle = eng.state == PlayState::Stopped && !eng.buffering;
                let mut play_target = None;
                {
                    let mut q = self.queue.lock().unwrap();
                    if let Some(src) = req.source {
                        if !src.is_empty() {
                            q.source = Some(src);
                        }
                    }
                    match mode.as_str() {
                        "now" => {
                            let idx = q.add_now(normalized);
                            play_target = Some(idx);
                        }
                        "end" => {
                            let idx = q.add_end(normalized, idle);
                            if idle {
                                play_target = Some(idx);
                            }
                        }
                        _ => {
                            if q.tracks.is_empty() {
                                let idx = q.add_end(normalized, idle);
                                if idle {
                                    play_target = Some(idx);
                                }
                            } else {
                                let idx = q.play_next(normalized);
                                if idle {
                                    play_target = Some(idx);
                                }
                            }
                        }
                    }
                }
                if let Some(idx) = play_target {
                    if let Err(e) = self.play_index_internal(idx) {
                        return err_response(e);
                    }
                }
                let q = self.queue.lock().unwrap();
                json!({ "ok": true, "total": q.tracks.len(), "gen": q.gen })
            }
            "queue_edit" => {
                let mode = req
                    .mode
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let mut q = self.queue.lock().unwrap();
                match mode.as_str() {
                    "add" => {
                        let Some(idx_i) = req.index else {
                            return err_response("queue_edit add requires an index");
                        };
                        if idx_i < 0 || (idx_i as usize) >= q.tracks.len() {
                            return err_response("index out of range");
                        }
                        let idx = idx_i as usize;
                        if let Some(ref want) = req.path {
                            if !want.is_empty() && q.tracks[idx].path != *want {
                                return err_response("stale");
                            }
                        }
                        if !q.queue_indices.contains(&idx) {
                            q.queue_indices.push(idx);
                            q.bump_gen();
                        }
                    }
                    "remove" => {
                        let Some(idx_i) = req.index else {
                            return err_response("queue_edit remove requires an index");
                        };
                        if idx_i < 0 || (idx_i as usize) >= q.tracks.len() {
                            return err_response("index out of range");
                        }
                        let idx = idx_i as usize;
                        if let Some(ref want) = req.path {
                            if !want.is_empty() && q.tracks[idx].path != *want {
                                return err_response("stale");
                            }
                        }
                        q.queue_indices.retain(|&x| x != idx);
                        q.bump_gen();
                    }
                    "move" => {
                        let (Some(from_i), Some(to_i)) = (req.index, req.to) else {
                            return err_response("queue_edit move requires index and to");
                        };
                        if from_i < 0 || to_i < 0 {
                            return err_response("queue position out of range");
                        }
                        if !q.move_queue_to(from_i as usize, to_i as usize) {
                            return err_response("queue position out of range");
                        }
                    }
                    "clear" => {
                        q.queue_indices.clear();
                        q.bump_gen();
                    }
                    other => {
                        return err_response(format!("queue_edit: unknown mode {other:?}"));
                    }
                }
                let mut resp = json!({ "ok": true, "gen": q.gen });
                if !q.queue_indices.is_empty() {
                    resp["queue"] = json!(q.queue_indices);
                }
                resp
            }
            "remove" => {
                let Some(idx_i) = req.index else {
                    return err_response("remove requires an index");
                };
                if idx_i < 0 {
                    return err_response("index out of range");
                }
                let idx = idx_i as usize;
                let state = self.engine.snapshot().state;
                let mut q = self.queue.lock().unwrap();
                if idx >= q.tracks.len() {
                    return err_response("index out of range");
                }
                if let Some(ref want) = req.path {
                    if !want.is_empty() && q.tracks[idx].path != *want {
                        return err_response("stale");
                    }
                }
                if q.index == idx as isize && state != PlayState::Stopped {
                    return err_response("cannot remove the current track");
                }
                q.remove_at(idx);
                json!({ "ok": true, "total": q.tracks.len(), "gen": q.gen })
            }
            "providers" => json!({
                "ok": true,
                "providers": catalog::list_providers(
                    self.soloist_enabled,
                    check_soloist_paths(&self.paths).is_ok(),
                ),
            }),
            "playlists" => {
                let prov = req.provider.as_deref().unwrap_or("local");
                let imports = self.imports.lock().unwrap();
                match catalog::fetch_playlists(prov, &self.paths, &imports, &self.spotify) {
                    Ok(pls) => json!({ "ok": true, "playlists": pls }),
                    Err(catalog::CatalogError::NeedsAuth(m)) => needs_auth_response(m),
                    Err(catalog::CatalogError::Message(m)) => err_response(m),
                }
            }
            "tracks" => {
                let prov = req.provider.as_deref().unwrap_or("local");
                let id = req.id.as_deref().unwrap_or("");
                let imports = self.imports.lock().unwrap();
                let cookies = self.config.lock().unwrap().ytmusic_cookies_from.clone();
                match catalog::fetch_tracks(prov, id, &self.paths, &imports, &self.spotify, &cookies)
                {
                    Ok(tracks) => json!({ "ok": true, "tracks": tracks }),
                    Err(catalog::CatalogError::NeedsAuth(m)) => needs_auth_response(m),
                    Err(catalog::CatalogError::Message(m)) => err_response(m),
                }
            }
            "search" => {
                let prov = req.provider.as_deref().unwrap_or("spotify");
                let query = req.query.as_deref().unwrap_or("");
                if query.trim().is_empty() {
                    return err_response("search requires a query");
                }
                let limit = req.limit.unwrap_or(20).clamp(1, 50) as usize;
                let imports = self.imports.lock().unwrap();
                let cookies = self.config.lock().unwrap().ytmusic_cookies_from.clone();
                match catalog::search_catalog(
                    prov,
                    query,
                    limit,
                    &self.paths,
                    &imports,
                    &self.spotify,
                    &cookies,
                ) {
                    Ok(tracks) => json!({ "ok": true, "tracks": tracks }),
                    Err(catalog::CatalogError::NeedsAuth(m)) => needs_auth_response(m),
                    Err(catalog::CatalogError::Message(m)) => err_response(m),
                }
            }
            "search_playlists" => {
                let prov = req.provider.as_deref().unwrap_or("spotify");
                let query = req.query.as_deref().unwrap_or("");
                if query.trim().is_empty() {
                    return err_response("search_playlists requires a query");
                }
                let limit = req.limit.unwrap_or(10).clamp(1, 30) as usize;
                let cookies = self.config.lock().unwrap().ytmusic_cookies_from.clone();
                match catalog::search_playlists_catalog(prov, query, limit, &self.spotify, &cookies)
                {
                    Ok(pls) => json!({ "ok": true, "playlists": pls }),
                    Err(catalog::CatalogError::NeedsAuth(m)) => needs_auth_response(m),
                    Err(catalog::CatalogError::Message(m)) => err_response(m),
                }
            }
            "load_provider" => {
                let prov = req.provider.as_deref().unwrap_or("local");
                let id = req.id.as_deref().unwrap_or("");
                let tracks = {
                    let imports = self.imports.lock().unwrap();
                    let cookies = self.config.lock().unwrap().ytmusic_cookies_from.clone();
                    match catalog::fetch_tracks(
                        prov,
                        id,
                        &self.paths,
                        &imports,
                        &self.spotify,
                        &cookies,
                    ) {
                        Ok(t) => t,
                        Err(catalog::CatalogError::NeedsAuth(m)) => return needs_auth_response(m),
                        Err(catalog::CatalogError::Message(m)) => return err_response(m),
                    }
                };
                if tracks.is_empty() {
                    return err_response("ロード可能な曲がありません");
                }
                let normalized: Vec<Track> =
                    tracks.into_iter().map(prepare_incoming_track).collect();
                let source = Some(Source {
                    provider: prov.to_string(),
                    id: id.to_string(),
                    name: id.to_string(),
                });
                let (total, gen_val) = {
                    let mut q = self.queue.lock().unwrap();
                    q.replace_all(normalized, 0, source);
                    (q.tracks.len(), q.gen)
                };
                if let Err(e) = self.play_index_internal(0) {
                    return err_response(e);
                }
                json!({ "ok": true, "total": total, "gen": gen_val })
            }
            "lyrics" => {
                let artist = req.artist.as_deref().unwrap_or("");
                let title = req.title.as_deref().unwrap_or("");
                if title.trim().is_empty() {
                    return err_response("lyrics requires a title");
                }
                match catalog::fetch_lyrics(artist, title) {
                    Ok((lines, synced)) => json!({ "ok": true, "lyrics": lines, "synced": synced }),
                    Err(e) => err_response(e),
                }
            }
            "history" => {
                let imports = self.imports.lock().unwrap();
                let list = load_history(&self.paths, &imports);
                json!({ "ok": true, "tracks": list })
            }
            "playlist_add" => {
                let name = req.name.as_deref().unwrap_or("");
                let tracks = req.tracks.unwrap_or_default();
                let imports = self.imports.lock().unwrap();
                match add_tracks_to_local_playlist(&self.paths, &imports, name, &tracks) {
                    Ok((added, skipped)) => json!({ "ok": true, "added": added, "skipped": skipped }),
                    Err(e) => err_response(e),
                }
            }
            "playlist_delete" => {
                let name = req.name.as_deref().unwrap_or("");
                match delete_local_playlist(&self.paths, name) {
                    Ok(()) => json!({ "ok": true }),
                    Err(e) => err_response(e),
                }
            }
            "playlist_remove_track" => {
                let name = req.name.as_deref().unwrap_or("");
                let Some(idx_i) = req.index else {
                    return err_response("playlist_remove_track requires an index");
                };
                if idx_i < 0 {
                    return err_response("index out of range");
                }
                let imports = self.imports.lock().unwrap();
                match remove_track_from_local_playlist(
                    &self.paths,
                    &imports,
                    name,
                    idx_i as usize,
                    req.path.as_deref(),
                ) {
                    Ok(()) => json!({ "ok": true }),
                    Err(e) => err_response(e),
                }
            }
            "spotify_destinations" => match self.spotify.destinations() {
                Ok(pls) => json!({ "ok": true, "playlists": pls }),
                Err(spotify::SpotifyError::NeedsAuth(m)) => needs_auth_response(m),
                Err(spotify::SpotifyError::Message(m)) => err_response(m),
            },
            "spotify_save" => {
                let mut track_ids: Vec<String> = req.uris;
                if track_ids.is_empty() {
                    track_ids = req
                        .tracks
                        .unwrap_or_default()
                        .into_iter()
                        .map(|t| t.path)
                        .collect();
                }
                if track_ids.is_empty() {
                    track_ids = req.args;
                }
                let new_name = req
                    .new_name
                    .or(req.name)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let explicit_id = req
                    .playlist_id
                    .or(req.id)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());

                let target_id = match (new_name, explicit_id) {
                    (Some(name), None) => match self.spotify.create_playlist(&name) {
                        Ok(id) => id,
                        Err(spotify::SpotifyError::NeedsAuth(m)) => return needs_auth_response(m),
                        Err(spotify::SpotifyError::Message(m)) => return err_response(m),
                    },
                    (None, Some(id)) => id,
                    (None, None) => "liked".to_string(),
                    (Some(_), Some(_)) => {
                        return err_response("spotify: specify either playlist_id or new_name");
                    }
                };

                match self.spotify.save_tracks(&target_id, &track_ids) {
                    Ok(added) => json!({
                        "ok": true,
                        "id": target_id,
                        "added": added,
                        "skipped": 0,
                    }),
                    Err(spotify::SpotifyError::NeedsAuth(m)) => needs_auth_response(m),
                    Err(spotify::SpotifyError::Message(m)) => err_response(m),
                }
            }
            "save_playlist_to_library" => {
                if let Some(ref prov) = req.provider {
                    if !prov.trim().eq_ignore_ascii_case("spotify") {
                        return err_response(format!("unsupported provider: {prov}"));
                    }
                }
                let id = req.id.as_deref().unwrap_or("");
                if id.trim().is_empty() {
                    return err_response("save_playlist_to_library requires an id");
                }
                match self.spotify.save_playlist_to_library(id) {
                    Ok(()) => json!({ "ok": true }),
                    Err(spotify::SpotifyError::NeedsAuth(m)) => needs_auth_response(m),
                    Err(spotify::SpotifyError::Message(m)) => err_response(m),
                }
            }
            "connect_spotify_playback" => {
                if self.soloist_enabled {
                    match check_soloist_paths(&self.paths) {
                        Ok(_) => json!({ "ok": true }),
                        Err(e) => err_response(e),
                    }
                } else {
                    match self.spotify.connect_playback_pkce() {
                        Ok(info) => json!({
                            "ok": true,
                            "username": info["username"],
                            "display_name": info["display_name"],
                            "product": info["product"],
                        }),
                        Err(e) => err_response(e),
                    }
                }
            }
            "integrations_status" => self.integrations_status_json(),
            "integrations_set" => {
                let mut cfg = self.config.lock().unwrap();
                if req.reset_client_id == Some(true) {
                    cfg.spotify_client_id.clear();
                    self.spotify.set_client_id("");
                } else if let Some(cid) = req.client_id {
                    let trimmed = cid.trim().to_string();
                    cfg.spotify_client_id = trimmed.clone();
                    self.spotify.set_client_id(&trimmed);
                }
                if let Some(cf) = req.cookies_from {
                    let trimmed = cf.trim().to_string();
                    cfg.ytmusic_cookies_from = trimmed.clone();
                    self.engine.set_cookies_from(trimmed);
                }
                if let Err(e) = cfg.save(&self.paths) {
                    return err_response(e);
                }
                drop(cfg);
                self.integrations_status_json()
            }
            "spotify_connect" => match self.spotify.connect_playback_pkce() {
                Ok(info) => json!({
                    "ok": true,
                    "username": info["username"],
                    "display_name": info["display_name"],
                    "product": info["product"],
                }),
                Err(e) => err_response(e),
            },
            "spotify_cancel_connect" => {
                self.spotify.cancel_connect();
                json!({ "ok": true })
            }
            "spotify_disconnect" => match self.spotify.disconnect() {
                Ok(()) => json!({ "ok": true }),
                Err(e) => err_response(e),
            },
            "spotify_test" => match self.spotify.test_connection() {
                Ok(info) => json!({
                    "ok": true,
                    "username": info["username"],
                    "display_name": info["display_name"],
                    "product": info["product"],
                }),
                Err(spotify::SpotifyError::NeedsAuth(m)) => needs_auth_response(m),
                Err(spotify::SpotifyError::Message(m)) => err_response(m),
            },
            "soloist_release" => {
                self.engine.release_soloist();
                json!({ "ok": true })
            }
            "ytmusic_test_cookies" => {
                let spec = req
                    .cookies_from
                    .unwrap_or_else(|| self.config.lock().unwrap().ytmusic_cookies_from.clone());
                match catalog::test_ytmusic_cookies(&spec) {
                    Ok(msg) => json!({ "ok": true, "message": msg }),
                    Err(e) => err_response(e),
                }
            }
            "plugin.commands" => json!({ "ok": true, "commands": [] }),
            "plugin.call" => err_response("plugins unavailable in cliamp-daemon"),
            other => err_response(format!("unknown command: {other}")),
        }
    }

    fn handle_v2_request(&self, v: Value) -> Value {
        let id = v.get("id").cloned().unwrap_or(Value::Null);
        let op = v
            .get("op")
            .or_else(|| v.get("cmd"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if op == "subscribe" {
            return json!({ "id": id, "ok": true, "result": { "snapshot": self.status_json() } });
        }
        let mut legacy = protocol::LegacyRequest {
            cmd: if op.is_empty() { "status".into() } else { op },
            value: v.get("value").and_then(|x| x.as_f64()),
            ..Default::default()
        };
        if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
            legacy.path = Some(p.to_string());
        }
        let res = self.handle_legacy_request(legacy);
        if res["ok"].as_bool() == Some(true) {
            json!({
                "id": id,
                "ok": true,
                "result": {
                    "snapshot": self.status_json(),
                    "raw": res,
                }
            })
        } else {
            json!({
                "id": id,
                "ok": false,
                "error": {
                    "code": "command_failed",
                    "message": res["error"].as_str().unwrap_or("command failed"),
                }
            })
        }
    }

    fn handle_line(&self, line: &[u8]) -> Value {
        if line.len() > MAX_LEGACY_REQUEST_BYTES {
            return err_response("request too large");
        }
        let Ok(raw_val) = serde_json::from_slice::<Value>(line) else {
            return err_response("invalid JSON");
        };
        if raw_val.get("version").is_some() {
            if line.len() >= MAX_V2_FRAME_BYTES {
                return json!({ "id": Value::Null, "ok": false, "error": { "code": "invalid_request" } });
            }
            if raw_val.get("version").and_then(|v| v.as_i64()) != Some(2) {
                return json!({
                    "id": raw_val.get("id").cloned().unwrap_or(Value::Null),
                    "ok": false,
                    "error": { "code": "invalid_version", "message": "unsupported IPC version" }
                });
            }
            return self.handle_v2_request(raw_val);
        }
        let Ok(req) = serde_json::from_value::<protocol::LegacyRequest>(raw_val) else {
            return err_response("invalid JSON");
        };
        self.handle_legacy_request(req)
    }

    async fn handle_client(self: Arc<Self>, stream: UnixStream) {
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);
        let mut line = Vec::with_capacity(4096);

        loop {
            line.clear();
            let n = match reader.read_until(b'\n', &mut line).await {
                Ok(n) => n,
                Err(_) => break,
            };
            if n == 0 {
                break;
            }
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            let st = Arc::clone(&self);
            // Large playlists can take time to encode. Reuse the request buffer
            // and keep both command handling and response encoding off the I/O loop.
            let (request, encoded) = tokio::task::spawn_blocking(move || {
                let response = st.handle_line(&line);
                let mut bytes = serde_json::to_vec(&response)
                    .unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
                bytes.push(b'\n');
                (line, bytes)
            })
            .await
            .unwrap_or_else(|_| (Vec::new(), b"{\"ok\":false,\"error\":\"internal panic\"}\n".to_vec()));
            line = request;
            if tx.write_all(&encoded).await.is_err() {
                break;
            }
        }
    }

    async fn handle_mpris_commands(
        self: Arc<Self>,
        mut rx: UnboundedReceiver<MprisCommand>,
    ) {
        while let Some(cmd) = rx.recv().await {
            let st = Arc::clone(&self);
            tokio::task::spawn_blocking(move || match cmd {
                MprisCommand::Play => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "play".into(),
                        ..Default::default()
                    });
                }
                MprisCommand::Pause => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "pause".into(),
                        ..Default::default()
                    });
                }
                MprisCommand::PlayPause => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "toggle".into(),
                        ..Default::default()
                    });
                }
                MprisCommand::Stop => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "stop".into(),
                        ..Default::default()
                    });
                }
                MprisCommand::Next => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "next".into(),
                        ..Default::default()
                    });
                }
                MprisCommand::Prev => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "prev".into(),
                        ..Default::default()
                    });
                }
                MprisCommand::SeekUs(us) => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "seek".into(),
                        value: Some(us as f64 / 1_000_000.0),
                        ..Default::default()
                    });
                }
                MprisCommand::SetPositionUs(us) => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "seek_to".into(),
                        value: Some((us.max(0) as f64) / 1_000_000.0),
                        ..Default::default()
                    });
                }
                MprisCommand::OpenUri(uri) => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "load".into(),
                        path: Some(uri),
                        ..Default::default()
                    });
                }
                MprisCommand::SetVolume(linear) => {
                    let pct = linear.clamp(0.0, 1.0);
                    let db = VOLUME_MIN_DB + pct * (VOLUME_MAX_DB - VOLUME_MIN_DB);
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "volume".into(),
                        value: Some(db),
                        ..Default::default()
                    });
                }
                MprisCommand::SetShuffle(val) => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "shuffle".into(),
                        value: Some(if val { 1.0 } else { 0.0 }),
                        ..Default::default()
                    });
                }
                MprisCommand::SetLoopStatus(mode) => {
                    let _ = st.handle_legacy_request(protocol::LegacyRequest {
                        cmd: "repeat".into(),
                        mode: Some(mode.as_api_str().into()),
                        ..Default::default()
                    });
                }
            });
        }
    }
}

fn prepare_incoming_track(mut tr: Track) -> Track {
    if !tr.stream && is_url(&tr.path) && !is_ytdl_url(&tr.path) {
        tr.stream = true;
    }
    if let Some(id) = tr.path.strip_prefix("spotify:track:") {
        if !id.is_empty() && !tr.meta.contains_key("spotify.id") {
            tr.meta.insert("spotify.id".into(), id.into());
        }
    }
    tr
}

struct SocketFilesGuard {
    owned_socket: Option<PathBuf>,
    pid: PathBuf,
}

impl Drop for SocketFilesGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.owned_socket {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_file(&self.pid);
    }
}

fn pid_file_for(sock: &Path) -> PathBuf {
    PathBuf::from(format!("{}.pid", sock.display()))
}

fn bind_standalone(path: &Path) -> io::Result<UnixListener> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match UnixListener::bind(path) {
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            // A manual invocation can share a machine with the socket unit. Only
            // recover a stale Unix socket, never unlink a live listener.
            use std::os::unix::fs::FileTypeExt;
            if fs::symlink_metadata(path)?.file_type().is_socket()
                && matches!(std::os::unix::net::UnixStream::connect(path),
                    Err(probe) if probe.kind() == io::ErrorKind::ConnectionRefused)
            {
                fs::remove_file(path)?;
                UnixListener::bind(path)
            } else {
                Err(e)
            }
        }
        result => result,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut initial_provider: Option<String> = None;
    let mut socket_override: Option<PathBuf> = None;
    let mut socket_activation = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-v" => {
                println!("cliamp {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--provider" => {
                initial_provider = args.next();
            }
            "--socket" => {
                socket_override = args.next().map(PathBuf::from);
            }
            "--socket-activation" => socket_activation = true,
            _ => {}
        }
    }

    let paths = AppPaths::discover();
    let (listener, sock_path) = if socket_activation {
        let listener = listenfd::ListenFd::from_env()
            .take_unix_listener(0)?
            .ok_or_else(|| anyhow::anyhow!("no listening socket passed by systemd"))?;
        let path = listener.local_addr()?.as_pathname()
            .ok_or_else(|| anyhow::anyhow!("expected a filesystem socket"))?
            .to_owned();
        listener.set_nonblocking(true)?;
        (UnixListener::from_std(listener)?, path)
    } else {
        let path = socket_override.unwrap_or_else(|| paths.default_socket_path());
        let listener = bind_standalone(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        (listener, path)
    };
    let pid_path = pid_file_for(&sock_path);
    let _ = fs::write(&pid_path, format!("{}\n", std::process::id()));
    let _guard = SocketFilesGuard {
        owned_socket: (!socket_activation).then_some(sock_path),
        pid: pid_path,
    };

    let state = DaemonState::new(paths, initial_provider.as_deref());
    state.sync_mpris_snapshot();

    let (mpris_tx, mpris_rx) = mpsc::unbounded_channel();
    tokio::spawn(Arc::clone(&state).handle_mpris_commands(mpris_rx));

    // セッションバスが無いヘッドレス環境でもエラーにせず続行する。
    let _mpris_conn = serve_mpris(Arc::clone(&state.mpris_snap), mpris_tx).await.ok();

    // トラック終了時の自動次曲再生 & MPRIS スナップショット更新
    let monitor_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        loop {
            interval.tick().await;
            let st = Arc::clone(&monitor_state);
            let _ = tokio::task::spawn_blocking(move || {
                let eng = st.engine.snapshot();
                if eng.ended {
                    let _ = st.advance_track(true, true);
                } else {
                    st.sync_mpris_snapshot();
                }
            })
            .await;
        }
    });

    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = sigterm.recv() => break,
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    tokio::spawn(Arc::clone(&state).handle_client(stream));
                }
            }
        }
    }

    state.engine.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixStream as StdUnixStream;

    #[test]
    fn ipc_socket_roundtrip_handles_capabilities_queue_and_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: tmp.path().join("cfg"),
            data_dir: tmp.path().join("data"),
            state_dir: tmp.path().join("state"),
        };
        let state = DaemonState::new(paths.clone(), Some("spotify"));

        let rt = tokio::runtime::Runtime::new().unwrap();
        let sock_path = tmp.path().join("cliamp.sock");
        let sock_clone = sock_path.clone();
        let state_srv = Arc::clone(&state);

        rt.spawn(async move {
            let listener = UnixListener::bind(&sock_clone).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            state_srv.handle_client(stream).await;
        });

        let mut client = loop {
            match StdUnixStream::connect(&sock_path) {
                Ok(s) => break s,
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let mut reader = std::io::BufReader::new(client.try_clone().unwrap());

        let mut call = |req: Value| -> Value {
            let mut s = req.to_string();
            s.push('\n');
            client.write_all(s.as_bytes()).unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };

        let caps = call(json!({ "cmd": "capabilities" }));
        assert_eq!(caps["ok"], true);
        assert_eq!(caps["api"], 1);
        assert!(caps["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "search_playlists"));
        assert!(caps["eq_presets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "Bass Boost"));

        let provs = call(json!({ "cmd": "providers" }));
        assert_eq!(provs["ok"], true);
        assert!(provs["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["key"] == "spotify"));

        let rep = call(json!({ "cmd": "repeat", "mode": "all" }));
        assert_eq!(rep["ok"], true);
        assert_eq!(rep["repeat"], "All");

        let vol = call(json!({ "cmd": "volume", "value": -12.0 }));
        assert_eq!(vol["ok"], true);
        assert_eq!(vol["volume"], -12.0);

        let eq = call(json!({ "cmd": "eq", "name": "Rock" }));
        assert_eq!(eq["ok"], true);
        assert_eq!(eq["eq_preset"], "Rock");

        let st = call(json!({ "cmd": "status" }));
        assert_eq!(st["ok"], true);
        assert_eq!(st["state"], "stopped");
        assert_eq!(st["repeat"], "All");
        assert_eq!(st["volume"], -12.0);

        // Queue operations
        {
            let mut q = state.queue.lock().unwrap();
            q.replace_all(
                vec![
                    Track {
                        path: "spotify:track:AAA".into(),
                        title: "One".into(),
                        ..Default::default()
                    },
                    Track {
                        path: "spotify:track:BBB".into(),
                        title: "Two".into(),
                        ..Default::default()
                    },
                ],
                0,
                Some(Source {
                    provider: "spotify".into(),
                    id: "pl1".into(),
                    name: "My List".into(),
                }),
            );
        }
        let qe = call(json!({ "cmd": "queue_edit", "mode": "add", "index": 1 }));
        assert_eq!(qe["ok"], true);
        assert_eq!(qe["queue"], json!([1]));

        let pl = call(json!({ "cmd": "playlist" }));
        assert_eq!(pl["tracks"][1]["queued"], 1);
        assert_eq!(pl["source"]["name"], "My List");

        let rm_stale = call(json!({ "cmd": "remove", "index": 1, "path": "wrong" }));
        assert_eq!(rm_stale["ok"], false);
        assert_eq!(rm_stale["error"], "stale");

        let rm_ok = call(json!({ "cmd": "remove", "index": 1 }));
        assert_eq!(rm_ok["ok"], true);
        assert_eq!(rm_ok["total"], 1);

        // New protocol / Soloist contract checks
        assert_eq!(protocol::soloist_volume_percent(-20.0), 46);
        assert_eq!(protocol::soloist_volume_percent(-60.0), 0);
        assert_eq!(protocol::soloist_volume_percent(0.0), 100);

        let sh_on = call(json!({ "cmd": "shuffle", "name": "on" }));
        assert_eq!(sh_on["ok"], true);
        assert_eq!(sh_on["shuffle"], true);
        let sh_off = call(json!({ "cmd": "shuffle", "name": "off" }));
        assert_eq!(sh_off["ok"], true);
        assert_eq!(sh_off["shuffle"], false);

        {
            let mut q = state.queue.lock().unwrap();
            q.replace_all(
                vec![
                    Track {
                        path: "spotify:track:AAA".into(),
                        title: "One".into(),
                        ..Default::default()
                    },
                    Track {
                        path: "spotify:track:BBB".into(),
                        title: "Two".into(),
                        ..Default::default()
                    },
                    Track {
                        path: "spotify:track:CCC".into(),
                        title: "Three".into(),
                        ..Default::default()
                    },
                ],
                0,
                None,
            );
        }
        let pl2 = call(json!({ "cmd": "playlist" }));
        assert_eq!(pl2["total"], 3);
        assert_eq!(pl2["up_next"], json!([1, 2]));

        let lrc_line = serde_json::to_value(protocol::LyricLine {
            sec: 12.5,
            text: "hello".into(),
        })
        .unwrap();
        assert_eq!(lrc_line["t"], 12.5);
        assert_eq!(lrc_line["text"], "hello");

        let dev_list = call(json!({ "cmd": "device", "name": "list" }));
        assert!(dev_list.get("device").is_none());
        if dev_list["ok"] == true {
            assert!(dev_list["devices"].is_array());
        }

        // Integration IPC commands roundtrip
        let ist0 = call(json!({ "cmd": "integrations_status" }));
        assert_eq!(ist0["ok"], true);
        assert_eq!(ist0["spotify"]["connected"], false);
        assert_eq!(ist0["spotify"]["using_default_client_id"], true);
        assert_eq!(ist0["ytmusic"]["cookies_from"], "");

        let ist1 = call(json!({
            "cmd": "integrations_set",
            "client_id": "custom_cid_999",
            "cookies_from": "chrome:/tmp/test-profile"
        }));
        assert_eq!(ist1["ok"], true);
        assert_eq!(ist1["spotify"]["custom_client_id"], "custom_cid_999");
        assert_eq!(ist1["spotify"]["using_default_client_id"], false);
        assert_eq!(ist1["ytmusic"]["cookies_from"], "chrome:/tmp/test-profile");

        let ist2 = call(json!({
            "cmd": "integrations_set",
            "reset_client_id": true,
            "cookies_from": ""
        }));
        assert_eq!(ist2["ok"], true);
        assert_eq!(ist2["spotify"]["custom_client_id"], "");
        assert_eq!(ist2["spotify"]["using_default_client_id"], true);
        assert_eq!(ist2["ytmusic"]["cookies_from"], "");

        assert_eq!(call(json!({ "cmd": "spotify_cancel_connect" }))["ok"], true);
        assert_eq!(call(json!({ "cmd": "spotify_disconnect" }))["ok"], true);
        assert_eq!(call(json!({ "cmd": "soloist_release" }))["ok"], true);
    }
}
