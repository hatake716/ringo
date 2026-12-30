//! Non-blocking IPC client connecting `ringo-shell-ui` to `ringo-comp`'s Unix socket.

use ringo_ipc::{
    default_ipc_socket_path, read_capped_line, write_json_line, CompositorCommand, CompositorEvent,
    IPC_MAX_LINE_BYTES,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

static NEXT_DRAIN_ID: AtomicUsize = AtomicUsize::new(1);

enum WriterMsg {
    Cmd(CompositorCommand),
    ReaderExited,
}

thread_local! {
    static DRAIN_CALLBACKS: RefCell<HashMap<usize, Box<dyn FnMut()>>> = RefCell::new(HashMap::new());
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    static PENDING_DRAINS: RefCell<VecDeque<usize>> = RefCell::new(VecDeque::new());
}

fn run_drain_callback(id: usize) {
    if DRAINING.with(|d| d.get()) {
        PENDING_DRAINS.with(|q| {
            let mut q = q.borrow_mut();
            if !q.contains(&id) {
                q.push_back(id);
            }
        });
        return;
    }
    DRAINING.with(|d| d.set(true));
    let mut next_id = Some(id);
    while let Some(cur_id) = next_id {
        let cb = DRAIN_CALLBACKS.with(|map| map.borrow_mut().remove(&cur_id));
        if let Some(mut f) = cb {
            f();
            DRAIN_CALLBACKS.with(|map| {
                map.borrow_mut().insert(cur_id, f);
            });
        }
        next_id = PENDING_DRAINS.with(|q| q.borrow_mut().pop_front());
    }
    DRAINING.with(|d| d.set(false));
}

fn schedule_drain(id: usize, scheduled: &Arc<AtomicBool>) {
    if !scheduled.swap(true, Ordering::AcqRel) {
        glib::MainContext::default().invoke(move || {
            run_drain_callback(id);
        });
    }
}

/// Coalesces redundant buffered events (`Snapshot` keeps latest; `DockEdgeHover` keeps latest per monitor)
/// while preserving ordering of all discrete events.
pub(crate) fn coalesce_ipc_events(raw: Vec<CompositorEvent>) -> Vec<CompositorEvent> {
    if raw.len() <= 1 {
        return raw;
    }
    let mut last_snapshot_idx: Option<usize> = None;
    let mut last_dock_hover_idx: HashMap<String, usize> = HashMap::new();
    for (idx, ev) in raw.iter().enumerate() {
        match ev {
            CompositorEvent::Snapshot { .. } => {
                last_snapshot_idx = Some(idx);
            }
            CompositorEvent::DockEdgeHover { monitor, .. } => {
                last_dock_hover_idx.insert(monitor.clone(), idx);
            }
            _ => {}
        }
    }
    let mut out = Vec::with_capacity(raw.len());
    for (idx, ev) in raw.into_iter().enumerate() {
        match &ev {
            CompositorEvent::Snapshot { .. } => {
                if last_snapshot_idx == Some(idx) {
                    out.push(ev);
                }
            }
            CompositorEvent::DockEdgeHover { monitor, .. } => {
                if last_dock_hover_idx.get(monitor).copied() == Some(idx) {
                    out.push(ev);
                }
            }
            _ => out.push(ev),
        }
    }
    out
}

#[derive(Clone)]
pub struct IpcClient {
    cmd_tx: Sender<WriterMsg>,
}

impl IpcClient {
    /// Creates an inert IPC client for `--desktop-smoke-test` without spawning threads or sockets.
    pub fn noop() -> Self {
        let (cmd_tx, _cmd_rx) = mpsc::channel();
        Self { cmd_tx }
    }

    /// Creates an in-memory IPC client + receiver pair for smoke tests that verify emitted commands.
    pub fn capturing() -> (Self, Receiver<CompositorCommand>) {
        let (w_tx, w_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(msg) = w_rx.recv() {
                if let WriterMsg::Cmd(cmd) = msg {
                    if cmd_tx.send(cmd).is_err() {
                        break;
                    }
                }
            }
        });
        (Self { cmd_tx: w_tx }, cmd_rx)
    }

    pub fn connect_async(on_event: impl Fn(CompositorEvent) + 'static) -> Self {
        let (cmd_tx, cmd_rx): (Sender<WriterMsg>, Receiver<WriterMsg>) = mpsc::channel();
        let (ev_tx, ev_rx): (Sender<CompositorEvent>, Receiver<CompositorEvent>) = mpsc::channel();

        let drain_id = NEXT_DRAIN_ID.fetch_add(1, Ordering::Relaxed);
        let scheduled = Arc::new(AtomicBool::new(false));
        let sched_cb = Arc::clone(&scheduled);
        DRAIN_CALLBACKS.with(|map| {
            map.borrow_mut().insert(
                drain_id,
                Box::new(move || {
                    sched_cb.store(false, Ordering::Release);
                    let mut batch = Vec::new();
                    while let Ok(ev) = ev_rx.try_recv() {
                        batch.push(ev);
                    }
                    for ev in coalesce_ipc_events(batch) {
                        on_event(ev);
                    }
                }),
            );
        });

        let socket_path = std::env::var_os("RINGO_SHELL_IPC")
            .map(PathBuf::from)
            .unwrap_or_else(default_ipc_socket_path);
        let sched_bg = Arc::clone(&scheduled);
        let exit_tx = cmd_tx.clone();

        std::thread::Builder::new()
            .name("ringo-ui-ipc".to_string())
            .spawn(move || {
                loop {
                    let Ok(stream) = UnixStream::connect(&socket_path) else {
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    };
                    let Ok(read_stream) = stream.try_clone() else {
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    };
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut write_stream = stream;
                    let ev_tx_reader = ev_tx.clone();
                    let sched_reader = Arc::clone(&sched_bg);
                    let exit_reader = exit_tx.clone();

                    // Spawn dedicated reader so incoming events never wait behind writes.
                    // Event-driven wakeup via MainContext::invoke eliminates idle polling.
                    let reader_handle = std::thread::spawn(move || {
                        let mut reader = BufReader::new(read_stream);
                        loop {
                            match read_capped_line(&mut reader, IPC_MAX_LINE_BYTES) {
                                Ok(Some(line)) => {
                                    if let Ok(ev) = serde_json::from_str::<CompositorEvent>(&line) {
                                        if ev_tx_reader.send(ev).is_err() {
                                            break;
                                        }
                                        schedule_drain(drain_id, &sched_reader);
                                    }
                                }
                                Ok(None) | Err(_) => break,
                            }
                        }
                        let _ = exit_reader.send(WriterMsg::ReaderExited);
                    });

                    // Blocking recv() gives 0 Hz idle wakeups while waking instantly on commands or EOF.
                    let _ = write_json_line(&mut write_stream, &CompositorCommand::RequestSnapshot);
                    loop {
                        match cmd_rx.recv() {
                            Ok(WriterMsg::Cmd(cmd)) => {
                                if write_json_line(&mut write_stream, &cmd).is_err() {
                                    break;
                                }
                            }
                            Ok(WriterMsg::ReaderExited) => {
                                if reader_handle.is_finished() {
                                    break;
                                }
                            }
                            Err(_) => {
                                let _ = write_stream.shutdown(std::net::Shutdown::Both);
                                let _ = reader_handle.join();
                                return;
                            }
                        }
                    }
                    let _ = write_stream.shutdown(std::net::Shutdown::Both);
                    let _ = reader_handle.join();
                    std::thread::sleep(Duration::from_millis(500));
                }
            })
            .ok();

        Self { cmd_tx }
    }

    pub fn send(&self, cmd: CompositorCommand) {
        let _ = self.cmd_tx.send(WriterMsg::Cmd(cmd));
    }
}
