mod blender;
mod broadcast;
mod protocol;
mod session;
mod settings;

use crate::blender::{new_uuid_v4, BlenderManager, BlenderRenderSettings};
use crate::broadcast::run_broadcaster;
use crate::protocol::{
    read_frame, InboundPacket, OutboundPacket, CLIENT_VERSION_MAJOR, CLIENT_VERSION_MINOR,
    CLIENT_VERSION_PATCH, PROTOCOL_VERSION,
};
use crate::session::{get_session_network_path, FileUpload, SessionManager};
use crate::settings::{cpu_count, machine_hostname, resolve_relative, ServerSettings, OS_NAME};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VERSION_STR: &str = "blendfarm-server 1.1.6 (protocol 7)";
const UPDATE_TIMING_MS: u128 = 300;

struct ConsoleBroadcaster {
    listeners: Mutex<Vec<std::sync::mpsc::Sender<String>>>,
}

impl ConsoleBroadcaster {
    fn new() -> Self {
        Self {
            listeners: Mutex::new(Vec::new()),
        }
    }

    fn subscribe(&self) -> std::sync::mpsc::Receiver<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.listeners.lock().unwrap().push(tx);
        rx
    }

    fn log_line(&self, line: &str) {
        println!("{line}");
        let mut listeners = self.listeners.lock().unwrap();
        let msg = format!("{line}\n");
        listeners.retain(|tx| tx.send(msg.clone()).is_ok());
    }
}

struct ServerState {
    settings: ServerSettings,
    blender: BlenderManager,
    sessions: Arc<SessionManager>,
    console: ConsoleBroadcaster,
    hostname: String,
    cores: i32,
}

fn send_reply(
    writer: &Arc<Mutex<TcpStream>>,
    req_id: Option<&str>,
    mut pkt: OutboundPacket,
) -> io::Result<()> {
    if let Some(id) = req_id {
        pkt.set_response_id(Some(id));
    }
    let mut guard = writer.lock().unwrap();
    pkt.write_frame(&mut *guard)
}

fn send_disconnect_error(writer: &Arc<Mutex<TcpStream>>, reason: &str) {
    let _ = send_reply(
        writer,
        None,
        OutboundPacket::Disconnected {
            is_error: true,
            reason: Some(reason.to_string()),
            request_id: None,
            response_id: None,
        },
    );
    let guard = writer.lock().unwrap();
    let _ = guard.shutdown(std::net::Shutdown::Both);
}

fn handle_client(stream: TcpStream, peer: SocketAddr, state: Arc<ServerState>) {
    let mut reader = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let writer = Arc::new(Mutex::new(stream));

    let mut is_authenticated = state
        .settings
        .basic_security_password
        .as_deref()
        .is_none_or(str::is_empty);
    let mut uploads: HashMap<String, FileUpload> = HashMap::new();
    let mut client_sessions: Vec<String> = Vec::new();
    let is_rendering = Arc::new(AtomicBool::new(false));
    let mut console_started = false;

    loop {
        let (header, body) = match read_frame(&mut reader) {
            Ok(v) => v,
            Err(_) => break,
        };
        if header != "consoleActivityResponse" {
            state
                .console
                .log_line(&format!("Received {header} [{}] from {peer}", body.len()));
        }
        let packet = match InboundPacket::decode(&header, &body) {
            Ok(p) => p,
            Err(e) => {
                state
                    .console
                    .log_line(&format!("Failed to parse {header}: {e}"));
                break;
            }
        };
        let req_id_owned = packet.request_id().map(ToString::to_string);
        let req_id = req_id_owned.as_deref();

        match packet {
            InboundPacket::CheckProtocol { .. } => {
                let _ = send_reply(
                    &writer,
                    req_id,
                    OutboundPacket::CheckProtocolResp {
                        client_version_major: CLIENT_VERSION_MAJOR,
                        client_version_minor: CLIENT_VERSION_MINOR,
                        client_version_patch: CLIENT_VERSION_PATCH,
                        protocol_version: PROTOCOL_VERSION,
                        request_id: None,
                        require_auth: !is_authenticated,
                        response_id: None,
                    },
                );
            }
            InboundPacket::Auth { pass, .. } => {
                if pass.as_deref() != state.settings.basic_security_password.as_deref() {
                    send_disconnect_error(&writer, "Wrong password");
                    break;
                }
                is_authenticated = true;
                let _ = send_reply(
                    &writer,
                    req_id,
                    OutboundPacket::AuthResponse {
                        is_authenticated: true,
                        request_id: None,
                        response_id: None,
                    },
                );
            }
            other => {
                if !is_authenticated {
                    send_disconnect_error(&writer, "Not authenticated");
                    break;
                }
                match other {
                    InboundPacket::ComputerInfo { .. } => {
                        let _ = send_reply(
                            &writer,
                            req_id,
                            OutboundPacket::ComputerInfoResp {
                                cores: state.cores,
                                cuda: false,
                                gpu: false,
                                name: Some(state.hostname.clone()),
                                os: Some(OS_NAME.to_string()),
                                request_id: None,
                                response_id: None,
                            },
                        );
                    }
                    InboundPacket::IsVersionAvailable { version, .. } => {
                        let ok = version
                            .as_deref()
                            .is_some_and(|v| state.blender.is_version_available(v));
                        let _ = send_reply(
                            &writer,
                            req_id,
                            OutboundPacket::IsVersionAvailableResp {
                                request_id: None,
                                response_id: None,
                                success: ok,
                            },
                        );
                    }
                    InboundPacket::ConsoleActivityRequest { .. } => {
                        if !console_started {
                            console_started = true;
                            let rx = state.console.subscribe();
                            let w = Arc::clone(&writer);
                            std::thread::spawn(move || {
                                while let Ok(text) = rx.recv() {
                                    if send_reply(
                                        &w,
                                        None,
                                        OutboundPacket::ConsoleActivityResponse {
                                            output: Some(text),
                                            request_id: None,
                                            response_id: None,
                                        },
                                    )
                                    .is_err()
                                    {
                                        break;
                                    }
                                }
                            });
                        }
                    }
                    InboundPacket::CheckSync {
                        file_id,
                        session_id,
                        ..
                    } => {
                        let ok = match session_id.as_deref() {
                            Some(sid) => match state.sessions.get_or_create(sid) {
                                Ok(sess) => {
                                    state.sessions.set_in_use(sid, true);
                                    sess.file_id == file_id
                                }
                                Err(_) => false,
                            },
                            None => false,
                        };
                        let _ = send_reply(
                            &writer,
                            req_id,
                            OutboundPacket::CheckSyncResp {
                                message: None,
                                request_id: None,
                                response_id: None,
                                success: ok,
                            },
                        );
                    }
                    InboundPacket::Recover { session_ids, .. } => {
                        let mut failed: Option<String> = None;
                        let mut recovered = Vec::new();
                        for sid in &session_ids {
                            if state.sessions.get(sid).is_some() {
                                state.sessions.set_in_use(sid, true);
                                recovered.push(sid.clone());
                            } else {
                                failed = Some(format!(
                                    "Failed to recover [{sid}], Session no longer exists.."
                                ));
                                break;
                            }
                        }
                        if let Some(msg) = failed {
                            let _ = send_reply(
                                &writer,
                                req_id,
                                OutboundPacket::RecoverResp {
                                    message: Some(msg),
                                    request_id: None,
                                    response_id: None,
                                    session_ids,
                                    success: false,
                                },
                            );
                        } else {
                            for sid in recovered {
                                if !client_sessions.contains(&sid) {
                                    client_sessions.push(sid);
                                }
                            }
                            let _ = send_reply(
                                &writer,
                                req_id,
                                OutboundPacket::RecoverResp {
                                    message: None,
                                    request_id: None,
                                    response_id: None,
                                    session_ids,
                                    success: true,
                                },
                            );
                        }
                    }
                    InboundPacket::SyncNetwork {
                        file_id,
                        linux_path,
                        session_id,
                        ..
                    } => {
                        let resp = (|| -> Result<OutboundPacket, String> {
                            let sid = session_id.as_deref().ok_or("Missing SessionID")?;
                            if !client_sessions.contains(&sid.to_string()) {
                                client_sessions.push(sid.to_string());
                            }
                            let sess = state.sessions.get_or_create(sid)?;
                            state.sessions.set_in_use(sid, true);
                            let upload_id = new_uuid_v4();
                            if file_id != sess.file_id {
                                state.sessions.mark_updating(sid, true);
                                let net_path = linux_path.as_deref().ok_or("Missing LinuxPath")?;
                                let sess_path = get_session_network_path(net_path, sid)
                                    .ok_or_else(|| format!("Invalid path [{net_path}]"))?;
                                if !sess_path.exists() {
                                    return Err(format!(
                                        "File does not exist [{}]",
                                        sess_path.display()
                                    ));
                                }
                                state
                                    .sessions
                                    .mark_updated(sid, file_id, Some(sess_path));
                            }
                            let same = state
                                .sessions
                                .get(sid)
                                .is_some_and(|s| s.file_id == file_id);
                            Ok(OutboundPacket::SyncResp {
                                message: None,
                                request_id: None,
                                response_id: None,
                                same_file: same,
                                success: true,
                                upload_id: Some(upload_id),
                            })
                        })();
                        let pkt = resp.unwrap_or_else(|e| OutboundPacket::SyncResp {
                            message: Some(format!("Failed due to exception:{e}")),
                            request_id: None,
                            response_id: None,
                            same_file: false,
                            success: false,
                            upload_id: None,
                        });
                        let _ = send_reply(&writer, req_id, pkt);
                    }
                    InboundPacket::Sync {
                        compression,
                        file_id,
                        session_id,
                        ..
                    } => {
                        let resp = (|| -> Result<OutboundPacket, String> {
                            let sid = session_id.as_deref().ok_or("Missing SessionID")?;
                            if !client_sessions.contains(&sid.to_string()) {
                                client_sessions.push(sid.to_string());
                            }
                            let sess = state.sessions.get_or_create(sid)?;
                            state.sessions.set_in_use(sid, true);
                            let upload_id = new_uuid_v4();
                            let same_file = file_id == sess.file_id;
                            if !same_file {
                                let target = state.sessions.blend_file_path(sid)?;
                                let upload =
                                    FileUpload::new(target, sid.to_string(), file_id, compression)
                                        .map_err(|e| e.to_string())?;
                                uploads.insert(upload_id.clone(), upload);
                                state.sessions.mark_updating(sid, false);
                            }
                            Ok(OutboundPacket::SyncResp {
                                message: None,
                                request_id: None,
                                response_id: None,
                                same_file,
                                success: true,
                                upload_id: Some(upload_id),
                            })
                        })();
                        let pkt = resp.unwrap_or_else(|e| OutboundPacket::SyncResp {
                            message: Some(format!("Failed due to exception:{e}")),
                            request_id: None,
                            response_id: None,
                            same_file: false,
                            success: false,
                            upload_id: None,
                        });
                        let _ = send_reply(&writer, req_id, pkt);
                    }
                    InboundPacket::SyncUpload {
                        data, upload_id, ..
                    } => {
                        let pkt = match upload_id.as_deref().and_then(|id| uploads.get_mut(id)) {
                            None => OutboundPacket::SyncUploadResp {
                                message: Some("Upload does not exist".into()),
                                request_id: None,
                                response_id: None,
                                success: false,
                            },
                            Some(up) => match up.write_chunk(&data) {
                                Ok(()) => OutboundPacket::SyncUploadResp {
                                    message: None,
                                    request_id: None,
                                    response_id: None,
                                    success: true,
                                },
                                Err(e) => OutboundPacket::SyncUploadResp {
                                    message: Some(format!("Failed due to exception:{e}")),
                                    request_id: None,
                                    response_id: None,
                                    success: false,
                                },
                            },
                        };
                        let _ = send_reply(&writer, req_id, pkt);
                    }
                    InboundPacket::SyncComplete { upload_id, .. } => {
                        let pkt = match upload_id.as_deref().and_then(|id| uploads.remove(id)) {
                            None => OutboundPacket::SyncCompleteResp {
                                message: None,
                                request_id: None,
                                response_id: None,
                                success: false,
                            },
                            Some(up) => {
                                let sid = up.session_id.clone();
                                let fid = up.file_id;
                                match up.finalize() {
                                    Ok(()) => {
                                        let _ = state.sessions.get_or_create(&sid);
                                        state.sessions.set_in_use(&sid, true);
                                        state.sessions.mark_updated(&sid, fid, None);
                                        OutboundPacket::SyncCompleteResp {
                                            message: None,
                                            request_id: None,
                                            response_id: None,
                                            success: true,
                                        }
                                    }
                                    Err(e) => OutboundPacket::SyncCompleteResp {
                                        message: Some(format!("Failed due to exception:{e}")),
                                        request_id: None,
                                        response_id: None,
                                        success: false,
                                    },
                                }
                            }
                        };
                        let _ = send_reply(&writer, req_id, pkt);
                    }
                    InboundPacket::IsBusy { .. } => {
                        let _ = send_reply(
                            &writer,
                            req_id,
                            OutboundPacket::IsBusyResp {
                                is_busy: state.blender.is_busy(),
                                request_id: None,
                                response_id: None,
                            },
                        );
                    }
                    InboundPacket::Prepare { version, .. } => {
                        let st = Arc::clone(&state);
                        let w = Arc::clone(&writer);
                        let req_id_s = req_id.map(ToString::to_string);
                        std::thread::spawn(move || {
                            let pkt = match version.as_deref() {
                                Some(v) => match st.blender.try_prepare(v) {
                                    Ok(()) => OutboundPacket::PrepareResp {
                                        message: None,
                                        request_id: None,
                                        response_id: None,
                                        success: true,
                                    },
                                    Err(_) => OutboundPacket::PrepareResp {
                                        message: Some(format!("Failed to prepare version {v}")),
                                        request_id: None,
                                        response_id: None,
                                        success: false,
                                    },
                                },
                                None => OutboundPacket::PrepareResp {
                                    message: Some("Failed to prepare version ".into()),
                                    request_id: None,
                                    response_id: None,
                                    success: false,
                                },
                            };
                            let _ = send_reply(&w, req_id_s.as_deref(), pkt);
                        });
                    }
                    InboundPacket::Peek {
                        session_id,
                        version,
                        ..
                    } => {
                        let st = Arc::clone(&state);
                        let w = Arc::clone(&writer);
                        let rend = Arc::clone(&is_rendering);
                        let req_id_s = req_id.map(ToString::to_string);
                        std::thread::spawn(move || {
                            let ver = version.as_deref().unwrap_or("");
                            if !st.blender.is_version_available(ver) {
                                let _ = send_reply(
                                    &w,
                                    req_id_s.as_deref(),
                                    OutboundPacket::PeekResp {
                                        cameras: Vec::new(),
                                        frame_end: 0,
                                        frame_start: 0,
                                        message: Some("Version not prepared..".into()),
                                        render_height: 0,
                                        render_width: 0,
                                        request_id: None,
                                        response_id: None,
                                        samples: 0,
                                        scenes: Vec::new(),
                                        selected_camera: None,
                                        selected_scene: None,
                                        success: false,
                                    },
                                );
                                return;
                            }
                            rend.store(true, Ordering::SeqCst);
                            let file_path = session_id
                                .as_deref()
                                .and_then(|sid| st.sessions.get_file_path(sid));
                            let pkt = match file_path {
                                None => OutboundPacket::PeekResp {
                                    cameras: Vec::new(),
                                    frame_end: 0,
                                    frame_start: 0,
                                    message: Some("Blend file was not available".into()),
                                    render_height: 0,
                                    render_width: 0,
                                    request_id: None,
                                    response_id: None,
                                    samples: 0,
                                    scenes: Vec::new(),
                                    selected_camera: None,
                                    selected_scene: None,
                                    success: false,
                                },
                                Some(fp) => match st.blender.peek(ver, &fp) {
                                    Ok(r) => r,
                                    Err(e) => OutboundPacket::PeekResp {
                                        cameras: Vec::new(),
                                        frame_end: 0,
                                        frame_start: 0,
                                        message: Some(format!("Exception:{e}")),
                                        render_height: 0,
                                        render_width: 0,
                                        request_id: None,
                                        response_id: None,
                                        samples: 0,
                                        scenes: Vec::new(),
                                        selected_camera: None,
                                        selected_scene: None,
                                        success: false,
                                    },
                                },
                            };
                            rend.store(false, Ordering::SeqCst);
                            let _ = send_reply(&w, req_id_s.as_deref(), pkt);
                        });
                    }
                    InboundPacket::RenderBatch {
                        file_id,
                        session_id,
                        settings,
                        task_id,
                        version,
                        ..
                    } => {
                        let st = Arc::clone(&state);
                        let w = Arc::clone(&writer);
                        let rend = Arc::clone(&is_rendering);
                        let req_id_s = req_id.map(ToString::to_string);
                        std::thread::spawn(move || {
                            let ver = version.as_deref().unwrap_or("");
                            if !st.blender.is_version_available(ver) {
                                let _ = send_reply(
                                    &w,
                                    req_id_s.as_deref(),
                                    OutboundPacket::RenderBatchResp {
                                        message: Some("Version not prepared..".into()),
                                        request_id: None,
                                        response_id: None,
                                        sub_task_ids: Vec::new(),
                                        success: false,
                                        task_id,
                                    },
                                );
                                return;
                            }
                            let Some(fp) = session_id
                                .as_deref()
                                .and_then(|sid| st.sessions.get_file_path(sid))
                            else {
                                let _ = send_reply(
                                    &w,
                                    req_id_s.as_deref(),
                                    OutboundPacket::RenderBatchResp {
                                        message: Some("Blend file was not available".into()),
                                        request_id: None,
                                        response_id: None,
                                        sub_task_ids: Vec::new(),
                                        success: false,
                                        task_id,
                                    },
                                );
                                return;
                            };

                            rend.store(true, Ordering::SeqCst);
                            let mut batch: Vec<BlenderRenderSettings> = settings
                                .iter()
                                .map(BlenderRenderSettings::from_packet)
                                .collect();
                            st.blender.finalize_settings(&mut batch);
                            let sub_ids: Vec<String> =
                                batch.iter().map(|b| b.task_id.clone()).collect();
                            let batch_snapshot: Vec<(String, String)> = batch
                                .iter()
                                .map(|b| (b.task_id.clone(), b.output.clone()))
                                .collect();

                            let mut last_update = Instant::now()
                                .checked_sub(Duration::from_millis(UPDATE_TIMING_MS as u64))
                                .unwrap_or_else(Instant::now);
                            let mut exceptions = Vec::new();
                            let task_id_status = task_id.clone();

                            let files_res = st.blender.render_batch(
                                ver,
                                &fp,
                                file_id,
                                &mut batch,
                                |status| {
                                    if last_update.elapsed().as_millis() > UPDATE_TIMING_MS {
                                        last_update = Instant::now();
                                        let _ = send_reply(
                                            &w,
                                            None,
                                            OutboundPacket::RenderInfoResp {
                                                request_id: None,
                                                response_id: None,
                                                task_id: task_id_status.clone(),
                                                tiles_finished: status.tiles_finish,
                                                tiles_total: status.tiles_total,
                                                time: 0,
                                                time_remaining: 0,
                                            },
                                        );
                                    }
                                },
                                |done_id| {
                                    if let Some((_, out_prefix)) =
                                        batch_snapshot.iter().find(|(tid, _)| tid == done_id)
                                    {
                                        if let Some(out_path) =
                                            BlenderManager::find_output(out_prefix)
                                        {
                                            if let Ok(data) = fs::read(&out_path) {
                                                let _ = send_reply(
                                                    &w,
                                                    None,
                                                    OutboundPacket::RenderBatchResult {
                                                        data,
                                                        request_id: None,
                                                        response_id: None,
                                                        success: true,
                                                        task_id: Some(done_id.to_string()),
                                                    },
                                                );
                                            }
                                        }
                                    }
                                },
                                |ex| exceptions.push(ex.to_string()),
                                |line| st.console.log_line(line),
                            );

                            rend.store(false, Ordering::SeqCst);

                            let pkt = match files_res {
                                Err(e) => OutboundPacket::RenderBatchResp {
                                    message: Some(format!("Exception:{e}")),
                                    request_id: None,
                                    response_id: None,
                                    sub_task_ids: Vec::new(),
                                    success: false,
                                    task_id,
                                },
                                Ok(files) => {
                                    let count = files.len();
                                    for f in files {
                                        let _ = fs::remove_file(f);
                                    }
                                    if count != settings.len() {
                                        OutboundPacket::RenderBatchResp {
                                            message: Some(if exceptions.is_empty() {
                                                "Missing Files?".into()
                                            } else {
                                                exceptions.join(", ")
                                            }),
                                            request_id: None,
                                            response_id: None,
                                            sub_task_ids: Vec::new(),
                                            success: false,
                                            task_id,
                                        }
                                    } else if !exceptions.is_empty() {
                                        OutboundPacket::RenderBatchResp {
                                            message: Some(exceptions.join(", ")),
                                            request_id: None,
                                            response_id: None,
                                            sub_task_ids: sub_ids,
                                            success: false,
                                            task_id,
                                        }
                                    } else {
                                        OutboundPacket::RenderBatchResp {
                                            message: None,
                                            request_id: None,
                                            response_id: None,
                                            sub_task_ids: sub_ids,
                                            success: true,
                                            task_id,
                                        }
                                    }
                                }
                            };
                            let _ = send_reply(&w, req_id_s.as_deref(), pkt);
                        });
                    }
                    InboundPacket::Render {
                        file_id,
                        session_id,
                        settings,
                        task_id,
                        version,
                        ..
                    } => {
                        let st = Arc::clone(&state);
                        let w = Arc::clone(&writer);
                        let rend = Arc::clone(&is_rendering);
                        let req_id_s = req_id.map(ToString::to_string);
                        std::thread::spawn(move || {
                            let ver = version.as_deref().unwrap_or("");
                            if !st.blender.is_version_available(ver) {
                                let _ = send_reply(
                                    &w,
                                    req_id_s.as_deref(),
                                    OutboundPacket::RenderResp {
                                        data: Vec::new(),
                                        message: Some("Version not prepared..".into()),
                                        request_id: None,
                                        response_id: None,
                                        success: false,
                                        task_id,
                                    },
                                );
                                return;
                            }
                            let Some(fp) = session_id
                                .as_deref()
                                .and_then(|sid| st.sessions.get_file_path(sid))
                            else {
                                let _ = send_reply(
                                    &w,
                                    req_id_s.as_deref(),
                                    OutboundPacket::RenderResp {
                                        data: Vec::new(),
                                        message: Some("Blend file was not available".into()),
                                        request_id: None,
                                        response_id: None,
                                        success: false,
                                        task_id,
                                    },
                                );
                                return;
                            };

                            rend.store(true, Ordering::SeqCst);
                            let pkt_model = settings.unwrap_or_default();
                            let mut batch = vec![BlenderRenderSettings::from_packet(&pkt_model)];
                            let mut last_update = Instant::now()
                                .checked_sub(Duration::from_millis(UPDATE_TIMING_MS as u64))
                                .unwrap_or_else(Instant::now);
                            let mut exceptions = Vec::new();
                            let task_id_status = task_id.clone();

                            let res = st.blender.render_batch(
                                ver,
                                &fp,
                                file_id,
                                &mut batch,
                                |status| {
                                    if last_update.elapsed().as_millis() > UPDATE_TIMING_MS {
                                        last_update = Instant::now();
                                        let _ = send_reply(
                                            &w,
                                            None,
                                            OutboundPacket::RenderInfoResp {
                                                request_id: None,
                                                response_id: None,
                                                task_id: task_id_status.clone(),
                                                tiles_finished: status.tiles_finish,
                                                tiles_total: status.tiles_total,
                                                time: 0,
                                                time_remaining: 0,
                                            },
                                        );
                                    }
                                },
                                |_| {},
                                |ex| exceptions.push(ex.to_string()),
                                |line| st.console.log_line(line),
                            );

                            rend.store(false, Ordering::SeqCst);

                            let pkt = match res {
                                Err(e) => OutboundPacket::RenderResp {
                                    data: Vec::new(),
                                    message: Some(format!("Exception:{e}")),
                                    request_id: None,
                                    response_id: None,
                                    success: false,
                                    task_id,
                                },
                                Ok(files) => match files.into_iter().next() {
                                    Some(out_path) if out_path.exists() => {
                                        match fs::read(&out_path) {
                                            Ok(data) => {
                                                let _ = fs::remove_file(&out_path);
                                                OutboundPacket::RenderResp {
                                                    data,
                                                    message: None,
                                                    request_id: None,
                                                    response_id: None,
                                                    success: true,
                                                    task_id,
                                                }
                                            }
                                            Err(e) => OutboundPacket::RenderResp {
                                                data: Vec::new(),
                                                message: Some(format!("Exception:{e}")),
                                                request_id: None,
                                                response_id: None,
                                                success: false,
                                                task_id,
                                            },
                                        }
                                    }
                                    _ => OutboundPacket::RenderResp {
                                        data: Vec::new(),
                                        message: Some(if exceptions.is_empty() {
                                            "Missing Files?".into()
                                        } else {
                                            exceptions.join(", ")
                                        }),
                                        request_id: None,
                                        response_id: None,
                                        success: false,
                                        task_id,
                                    },
                                },
                            };
                            let _ = send_reply(&w, req_id_s.as_deref(), pkt);
                        });
                    }
                    InboundPacket::CancelRender { .. } => {
                        state.blender.cancel();
                        is_rendering.store(false, Ordering::SeqCst);
                    }
                    InboundPacket::CheckProtocol { .. }
                    | InboundPacket::Auth { .. }
                    | InboundPacket::Unknown { .. } => {}
                }
            }
        }
    }

    state.sessions.cleanup_delayed(10_000, client_sessions);
    if is_rendering.swap(false, Ordering::SeqCst) {
        state.blender.cancel();
    }
}

fn self_check() -> Result<(), String> {
    use std::io::Cursor;

    let tmp = std::env::temp_dir().join(format!("blendfarm-selfcheck-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("BlenderData/nix-blender-linux64"))
        .map_err(|e| format!("mkdir failed: {e}"))?;
    fs::write(tmp.join("VersionCustom"), "nix-blender\n").map_err(|e| e.to_string())?;
    fs::write(
        tmp.join("ServerSettings"),
        r#"{"Port":0,"BroadcastPort":-1,"BypassScriptUpdate":false,"BasicSecurityPassword":null}"#,
    )
    .map_err(|e| e.to_string())?;
    let fake_blender = tmp.join("BlenderData/nix-blender-linux64/blender");
    fs::write(&fake_blender, "#!/bin/sh\nexit 0\n").map_err(|e| e.to_string())?;

    let settings = ServerSettings::load_from_dir(&tmp);
    let mgr = BlenderManager::new(tmp.clone(), &settings);
    if !mgr.is_version_available("nix-blender") {
        return Err("nix-blender should be reported available".into());
    }
    let render_py = mgr.render_script_path()?;
    let peek_py = mgr.peek_script_path()?;
    if !render_py.exists() || !peek_py.exists() {
        return Err("embedded scripts were not written".into());
    }

    let mut frame_buf = Vec::new();
    let sample = OutboundPacket::ComputerInfoResp {
        cores: 16,
        cuda: false,
        gpu: false,
        name: Some("nixos".into()),
        os: Some("linux64".into()),
        request_id: None,
        response_id: Some("r2".into()),
    };
    sample.write_frame(&mut frame_buf).map_err(|e| e.to_string())?;
    let (hdr, body) = read_frame(&mut Cursor::new(&frame_buf)).map_err(|e| e.to_string())?;
    if hdr != "computerInfoResp" || body.is_empty() {
        return Err("frame roundtrip mismatch".into());
    }

    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let state = Arc::new(ServerState {
        settings: settings.clone(),
        blender: mgr,
        sessions: Arc::new(SessionManager::new(resolve_relative(
            &tmp,
            &settings.blender_files,
        ))),
        console: ConsoleBroadcaster::new(),
        hostname: "selfcheck".into(),
        cores: 4,
    });
    let st_srv = Arc::clone(&state);
    let srv_thread = std::thread::spawn(move || {
        if let Ok((stream, peer)) = listener.accept() {
            handle_client(stream, peer, st_srv);
        }
    });

    let mut client = TcpStream::connect(addr).map_err(|e| e.to_string())?;
    let mut w = protocol::BinWriter::new();
    w.write_i32(1);
    w.write_i32(0);
    w.write_i32(5);
    w.write_i32(7);
    w.write_opt_string(Some("chk1"));
    w.write_opt_string(None);
    let mut hdr_padded = [b'_'; 24];
    hdr_padded[..13].copy_from_slice(b"checkProtocol");
    client.write_all(&hdr_padded).map_err(|e| e.to_string())?;
    client
        .write_all(&(w.buf.len() as i32).to_le_bytes())
        .map_err(|e| e.to_string())?;
    client.write_all(&w.buf).map_err(|e| e.to_string())?;
    client.flush().map_err(|e| e.to_string())?;
    let (rh, _rb) = read_frame(&mut client).map_err(|e| e.to_string())?;
    if rh != "checkProtocolResp" {
        return Err(format!("unexpected handshake response: {rh}"));
    }
    drop(client);
    let _ = srv_thread.join();
    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

static STOP_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP_FLAG.store(true, Ordering::SeqCst);
}

fn install_signals() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

fn run_server(base_dir: PathBuf) -> Result<(), String> {
    install_signals();
    let settings = ServerSettings::load_from_dir(&base_dir);
    let hostname = machine_hostname();
    let cores = cpu_count();

    println!("Port: {}", settings.port);
    println!("Cleaning up old sessions..");
    let sessions = Arc::new(SessionManager::new(resolve_relative(
        &base_dir,
        &settings.blender_files,
    )));
    sessions.cleanup_all_files();

    println!("Server OS: {OS_NAME}");
    let blender = BlenderManager::new(base_dir, &settings);
    let state = Arc::new(ServerState {
        settings: settings.clone(),
        blender,
        sessions,
        console: ConsoleBroadcaster::new(),
        hostname: hostname.clone(),
        cores,
    });

    let port = u16::try_from(settings.port).map_err(|_| format!("invalid port: {}", settings.port))?;
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| format!("failed to bind TCP port {port}: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to set nonblocking: {e}"))?;

    let running = Arc::new(AtomicBool::new(true));
    if settings.broadcast_port > 0 {
        let b_port = settings.broadcast_port as u16;
        let run_flag = Arc::clone(&running);
        std::thread::spawn(move || {
            run_broadcaster(run_flag, hostname, port, b_port);
        });
    }

    println!("Server Started");

    while !STOP_FLAG.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                let st = Arc::clone(&state);
                std::thread::spawn(move || {
                    handle_client(stream, peer, st);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("TCP accept error: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    running.store(false, Ordering::SeqCst);
    state.blender.cancel();
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{VERSION_STR}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--self-check") {
        return match self_check() {
            Ok(()) => {
                println!("blendfarm-server self-check OK");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("blendfarm-server self-check failed: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let base_dir: PathBuf = env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
    match run_server(base_dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("blendfarm-server error: {e}");
            ExitCode::FAILURE
        }
    }
}
