//! Non-blocking Unix domain socket IPC server integrated directly into `calloop`.
//!
//! Enforces `IPC_MAX_LINE_BYTES` per message and bounds per-client write buffers so a slow
//! or disconnected UI process can never cause unbounded memory growth in `ringo-comp`.

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};
use ringo_ipc::{
    read_capped_line, CompositorCommand, CompositorEvent, IPC_MAX_LINE_BYTES,
};
use std::collections::VecDeque;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

const MAX_CLIENTS: usize = 8;
const MAX_QUEUED_EVENTS: usize = 256;

struct IpcClient {
    id: u64,
    stream: UnixStream,
    read_buf: Vec<u8>,
    write_queue: VecDeque<Vec<u8>>,
}

impl IpcClient {
    fn queue_encoded(&mut self, mut bytes: Vec<u8>) {
        if self.write_queue.len() >= MAX_QUEUED_EVENTS {
            // Drop oldest non-critical queued event to keep memory strictly bounded.
            self.write_queue.pop_front();
        }
        bytes.push(b'\n');
        self.write_queue.push_back(bytes);
    }

    fn flush_writes(&mut self) -> io::Result<()> {
        while let Some(front) = self.write_queue.front() {
            match self.stream.write(front) {
                Ok(0) => {
                    return Err(io::Error::new(ErrorKind::BrokenPipe, "IPC client closed"));
                }
                Ok(n) if n == front.len() => {
                    self.write_queue.pop_front();
                }
                Ok(n) => {
                    let front_mut = self.write_queue.front_mut().unwrap();
                    front_mut.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn drain_commands(&mut self) -> io::Result<(Vec<CompositorCommand>, bool)> {
        let mut tmp = [0u8; 4096];
        let mut eof = false;
        loop {
            match self.stream.read(&mut tmp) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    if self.read_buf.len() + n > IPC_MAX_LINE_BYTES * 2 {
                        return Err(io::Error::new(
                            ErrorKind::InvalidData,
                            "IPC read buffer overflow",
                        ));
                    }
                    self.read_buf.extend_from_slice(&tmp[..n]);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }

        let mut cmds = Vec::new();
        while let Some(pos) = self.read_buf.iter().position(|&b| b == b'\n') {
            if pos > IPC_MAX_LINE_BYTES {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "IPC line exceeded max limit",
                ));
            }
            let line: Vec<u8> = self.read_buf.drain(..=pos).collect();
            let trimmed = &line[..line.len().saturating_sub(1)];
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_slice::<CompositorCommand>(trimmed) {
                Ok(cmd) => cmds.push(cmd),
                Err(err) => {
                    tracing::warn!("invalid IPC command JSON: {err}");
                }
            }
        }

        Ok((cmds, eof))
    }
}

pub struct IpcServer {
    socket_path: PathBuf,
    listener: UnixListener,
    clients: Vec<IpcClient>,
    next_id: u64,
    pending_commands: Vec<CompositorCommand>,
}

impl IpcServer {
    pub fn bind(socket_path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = socket_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        // Restrict IPC socket to current user only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
        }
        tracing::info!("IPC listening on {}", socket_path.display());
        Ok(Self {
            socket_path,
            listener,
            clients: Vec::new(),
            next_id: 1,
            pending_commands: Vec::new(),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn listener_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    pub fn accept_pending(&mut self) -> Vec<u64> {
        let mut accepted = Vec::new();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if self.clients.len() >= MAX_CLIENTS {
                        tracing::warn!("IPC max clients reached, dropping new connection");
                        drop(stream);
                        continue;
                    }
                    if let Err(err) = stream.set_nonblocking(true) {
                        tracing::warn!("IPC set_nonblocking failed: {err}");
                        continue;
                    }
                    let id = self.next_id;
                    self.next_id += 1;
                    self.clients.push(IpcClient {
                        id,
                        stream,
                        read_buf: Vec::new(),
                        write_queue: VecDeque::new(),
                    });
                    accepted.push(id);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    tracing::warn!("IPC accept error: {e}");
                    break;
                }
            }
        }
        accepted
    }

    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Polls all connected clients for incoming commands and flushes pending outgoing events.
    pub fn poll_io(&mut self) -> Vec<CompositorCommand> {
        let mut cmds = std::mem::take(&mut self.pending_commands);
        let mut drop_ids = Vec::new();
        for client in &mut self.clients {
            match client.drain_commands() {
                Ok((mut client_cmds, eof)) => {
                    cmds.append(&mut client_cmds);
                    if eof {
                        drop_ids.push(client.id);
                    }
                }
                Err(err) => {
                    tracing::debug!("IPC client {} read error: {err}", client.id);
                    drop_ids.push(client.id);
                    continue;
                }
            }
            if let Err(err) = client.flush_writes() {
                tracing::debug!("IPC client {} write error: {err}", client.id);
                drop_ids.push(client.id);
            }
        }
        if !drop_ids.is_empty() {
            self.clients.retain(|c| !drop_ids.contains(&c.id));
        }
        cmds
    }

    pub fn broadcast(&mut self, event: &CompositorEvent) {
        if self.clients.is_empty() {
            return;
        }
        let encoded = match serde_json::to_vec(event) {
            Ok(v) if v.len() + 1 <= IPC_MAX_LINE_BYTES => v,
            Ok(v) => {
                tracing::warn!("dropping oversized IPC event ({} bytes)", v.len());
                return;
            }
            Err(err) => {
                tracing::warn!("failed to encode IPC event: {err}");
                return;
            }
        };
        let mut drop_ids = Vec::new();
        for client in &mut self.clients {
            client.queue_encoded(encoded.clone());
            if let Err(err) = client.flush_writes() {
                tracing::debug!("IPC client {} disconnected during broadcast: {err}", client.id);
                drop_ids.push(client.id);
            }
        }
        if !drop_ids.is_empty() {
            self.clients.retain(|c| !drop_ids.contains(&c.id));
        }
    }

    pub fn send_to(&mut self, client_id: u64, event: &CompositorEvent) {
        let Ok(encoded) = serde_json::to_vec(event) else {
            return;
        };
        if encoded.len() + 1 > IPC_MAX_LINE_BYTES {
            return;
        }
        if let Some(client) = self.clients.iter_mut().find(|c| c.id == client_id) {
            client.queue_encoded(encoded);
            let _ = client.flush_writes();
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Helper for registering the IPC listener fd in `calloop` (zero polling).
pub fn register_ipc_listener<D: 'static>(
    handle: &LoopHandle<'_, D>,
    fd: RawFd,
    mut on_readable: impl FnMut(&mut D) + 'static,
) -> calloop::Result<calloop::RegistrationToken> {
    // SAFETY: IpcServer owns the underlying socket and keeps it alive for the loop's lifetime.
    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    let source = Generic::new(borrowed, Interest::READ, Mode::Level);
    handle
        .insert_source(source, move |_, _, data| {
            on_readable(data);
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.error.into())
}

/// Blocking helper used by tests and diagnostics tools.
pub fn read_event_blocking(stream: &mut UnixStream) -> io::Result<Option<CompositorEvent>> {
    let mut reader = BufReader::new(stream);
    let Some(line) = read_capped_line(&mut reader, IPC_MAX_LINE_BYTES)? else {
        return Ok(None);
    };
    serde_json::from_str(&line)
        .map(Some)
        .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}
