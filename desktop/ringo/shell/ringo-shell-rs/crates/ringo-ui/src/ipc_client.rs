//! Non-blocking IPC client connecting `ringo-shell-ui` to `ringo-comp`'s Unix socket.

use ringo_ipc::{
    default_ipc_socket_path, read_capped_line, write_json_line, CompositorCommand, CompositorEvent,
    IPC_MAX_LINE_BYTES,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

static NEXT_DRAIN_ID: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static DRAIN_CALLBACKS: RefCell<HashMap<usize, Box<dyn FnMut()>>> = RefCell::new(HashMap::new());
}

fn run_drain_callback(id: usize) {
    // Take callback out while executing to avoid RefCell borrow conflicts on re-entrant UI updates.
    let cb = DRAIN_CALLBACKS.with(|map| map.borrow_mut().remove(&id));
    if let Some(mut f) = cb {
        f();
        DRAIN_CALLBACKS.with(|map| {
            map.borrow_mut().insert(id, f);
        });
    }
}

fn schedule_drain(id: usize, scheduled: &Arc<AtomicBool>) {
    if !scheduled.swap(true, Ordering::AcqRel) {
        glib::MainContext::default().invoke(move || {
            run_drain_callback(id);
        });
    }
}

#[derive(Clone)]
pub struct IpcClient {
    cmd_tx: Sender<CompositorCommand>,
}

impl IpcClient {
    /// Creates an inert IPC client for `--desktop-smoke-test` without spawning threads or sockets.
    pub fn noop() -> Self {
        let (cmd_tx, _cmd_rx) = mpsc::channel();
        Self { cmd_tx }
    }

    /// Creates an in-memory IPC client + receiver pair for smoke tests that verify emitted commands.
    pub fn capturing() -> (Self, Receiver<CompositorCommand>) {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        (Self { cmd_tx }, cmd_rx)
    }

    pub fn connect_async(on_event: impl Fn(CompositorEvent) + 'static) -> Self {
        let (cmd_tx, cmd_rx): (Sender<CompositorCommand>, Receiver<CompositorCommand>) =
            mpsc::channel();
        let (ev_tx, ev_rx): (Sender<CompositorEvent>, Receiver<CompositorEvent>) = mpsc::channel();

        let drain_id = NEXT_DRAIN_ID.fetch_add(1, Ordering::Relaxed);
        let scheduled = Arc::new(AtomicBool::new(false));
        let sched_cb = Arc::clone(&scheduled);
        DRAIN_CALLBACKS.with(|map| {
            map.borrow_mut().insert(
                drain_id,
                Box::new(move || {
                    sched_cb.store(false, Ordering::Release);
                    while let Ok(ev) = ev_rx.try_recv() {
                        on_event(ev);
                    }
                }),
            );
        });

        let socket_path = std::env::var_os("RINGO_SHELL_IPC")
            .map(PathBuf::from)
            .unwrap_or_else(default_ipc_socket_path);
        let sched_bg = Arc::clone(&scheduled);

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
                    });

                    // Drain outgoing commands until reader drops.
                    let _ = write_json_line(&mut write_stream, &CompositorCommand::RequestSnapshot);
                    while !reader_handle.is_finished() {
                        match cmd_rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(cmd) => {
                                if write_json_line(&mut write_stream, &cmd).is_err() {
                                    break;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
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
        let _ = self.cmd_tx.send(cmd);
    }
}
