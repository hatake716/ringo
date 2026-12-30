//! Non-blocking Unix domain socket IPC server integrated directly into `calloop`.
//!
//! Enforces `IPC_MAX_LINE_BYTES` per message, caps per-client write queues by both count
//! and byte weight (`MAX_CLIENT_QUEUE_BYTES`), coalesces superseded `Snapshot` and
//! `DockEdgeHover` events in-place, uses cursor offsets instead of `Vec::drain` memmoves,
//! and registers accepted client fds directly in `calloop` for zero-poll event dispatch.

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use ringo_ipc::{
    read_capped_line, CompositorCommand, CompositorEvent, IPC_MAX_LINE_BYTES,
};
use std::collections::VecDeque;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_CLIENTS: usize = 8;
const MAX_QUEUED_EVENTS: usize = 256;
const MAX_CLIENT_QUEUE_BYTES: usize = 4 * 1024 * 1024; // 4 MiB hard cap per client

#[derive(Debug, Clone, PartialEq, Eq)]
enum CoalesceTag {
    Snapshot,
    DockEdgeHover(String),
    Critical,
    Normal,
}

impl CoalesceTag {
    fn from_event(ev: &CompositorEvent) -> Self {
        match ev {
            CompositorEvent::Snapshot { .. } => Self::Snapshot,
            CompositorEvent::DockEdgeHover { monitor, .. } => Self::DockEdgeHover(monitor.clone()),
            CompositorEvent::Shutdown
            | CompositorEvent::PolkitPrompt(_)
            | CompositorEvent::PolkitDismissed(_)
            | CompositorEvent::EndSessionPrompt(_)
            | CompositorEvent::EndSessionDismissed => Self::Critical,
            _ => Self::Normal,
        }
    }

    fn is_coalescible(&self) -> bool {
        matches!(self, Self::Snapshot | Self::DockEdgeHover(_))
    }

    fn is_critical(&self) -> bool {
        matches!(self, Self::Critical)
    }
}

struct QueuedFrame {
    tag: CoalesceTag,
    bytes: Arc<[u8]>,
    offset: usize,
}

struct IpcClient {
    id: u64,
    stream: UnixStream,
    read_buf: Vec<u8>,
    read_offset: usize,
    write_queue: VecDeque<QueuedFrame>,
    queued_bytes: usize,
    token: Option<RegistrationToken>,
    write_token: Option<RegistrationToken>,
    want_write: bool,
}

impl IpcClient {
    fn new(id: u64, stream: UnixStream) -> Self {
        Self {
            id,
            stream,
            read_buf: Vec::new(),
            read_offset: 0,
            write_queue: VecDeque::new(),
            queued_bytes: 0,
            token: None,
            write_token: None,
            want_write: false,
        }
    }

    fn queue_encoded(&mut self, tag: CoalesceTag, bytes: Arc<[u8]>) -> bool {
        let new_len = bytes.len();
        if tag.is_coalescible() {
            // Replace any superseded unsent frame (offset == 0) in-place to avoid queue bloat.
            if let Some(existing) = self
                .write_queue
                .iter_mut()
                .rev()
                .find(|f| f.offset == 0 && f.tag == tag)
            {
                let old_len = existing.bytes.len();
                self.queued_bytes = self
                    .queued_bytes
                    .saturating_sub(old_len)
                    .saturating_add(new_len);
                existing.bytes = bytes;
                return true;
            }
        }

        // Enforce both message count and hard byte cap by evicting oldest non-critical frames.
        while self.write_queue.len() >= MAX_QUEUED_EVENTS
            || self.queued_bytes.saturating_add(new_len) > MAX_CLIENT_QUEUE_BYTES
        {
            let evict_idx = self
                .write_queue
                .iter()
                .position(|f| f.offset == 0 && !f.tag.is_critical());
            let Some(idx) = evict_idx else {
                // Queue is completely full of critical / partially-written frames; drop or disconnect.
                if tag.is_critical() {
                    return false;
                }
                return true;
            };
            if let Some(removed) = self.write_queue.remove(idx) {
                self.queued_bytes = self
                    .queued_bytes
                    .saturating_sub(removed.bytes.len().saturating_sub(removed.offset));
            }
        }

        self.queued_bytes = self.queued_bytes.saturating_add(new_len);
        self.write_queue.push_back(QueuedFrame {
            tag,
            bytes,
            offset: 0,
        });
        true
    }

    fn flush_writes(&mut self) -> io::Result<()> {
        while let Some(front) = self.write_queue.front_mut() {
            let slice = &front.bytes[front.offset..];
            if slice.is_empty() {
                self.write_queue.pop_front();
                continue;
            }
            match self.stream.write(slice) {
                Ok(0) => {
                    return Err(io::Error::new(ErrorKind::BrokenPipe, "IPC client closed"));
                }
                Ok(n) if n == slice.len() => {
                    self.queued_bytes = self.queued_bytes.saturating_sub(n);
                    self.write_queue.pop_front();
                }
                Ok(n) => {
                    front.offset += n;
                    self.queued_bytes = self.queued_bytes.saturating_sub(n);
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
                    let unread = self.read_buf.len().saturating_sub(self.read_offset);
                    if unread + n > IPC_MAX_LINE_BYTES * 2 {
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
        while let Some(rel_pos) = self.read_buf[self.read_offset..]
            .iter()
            .position(|&b| b == b'\n')
        {
            if rel_pos > IPC_MAX_LINE_BYTES {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "IPC line exceeded max limit",
                ));
            }
            let start = self.read_offset;
            let end = start + rel_pos;
            self.read_offset = end + 1;
            let trimmed = &self.read_buf[start..end];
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

        // Compact once per batch instead of shifting memory on every line.
        if self.read_offset == self.read_buf.len() {
            self.read_buf.clear();
            self.read_offset = 0;
        } else if self.read_offset > 4096 && self.read_offset * 2 >= self.read_buf.len() {
            let remaining = self.read_buf.len() - self.read_offset;
            self.read_buf.copy_within(self.read_offset.., 0);
            self.read_buf.truncate(remaining);
            self.read_offset = 0;
        }

        Ok((cmds, eof))
    }
}

fn encode_event_line(event: &CompositorEvent) -> Option<Arc<[u8]>> {
    match serde_json::to_vec(event) {
        Ok(mut v) if v.len() + 1 <= IPC_MAX_LINE_BYTES => {
            v.push(b'\n');
            Some(Arc::from(v))
        }
        Ok(v) => {
            tracing::warn!("dropping oversized IPC event ({} bytes)", v.len());
            None
        }
        Err(err) => {
            tracing::warn!("failed to encode IPC event: {err}");
            None
        }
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
                    self.clients.push(IpcClient::new(id, stream));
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

    /// Registers newly accepted IPC client fds directly with `calloop` so commands and
    /// deferred writes wake immediately without event-loop polling.
    pub fn register_client_sources<D: 'static>(
        &mut self,
        ids: &[u64],
        handle: &LoopHandle<'_, D>,
        on_client_event: impl Fn(&mut D) + Clone + 'static,
    ) {
        for &id in ids {
            let Some(client) = self.clients.iter_mut().find(|c| c.id == id) else {
                continue;
            };
            if client.token.is_some() {
                continue;
            }
            let Ok(dup_stream) = client.stream.try_clone() else {
                continue;
            };
            let source = Generic::new(dup_stream, Interest::READ, Mode::Level);
            let cb = on_client_event.clone();
            if let Ok(tok) = handle.insert_source(source, move |_, _, data| {
                cb(data);
                Ok(PostAction::Continue)
            }) {
                client.token = Some(tok);
                client.want_write = false;
            }
        }
    }

    /// Updates `calloop` interest masks for all registered clients (`READ` vs `READ` + transient
    /// `WRITE` when backpressured writes remain queued) and removes tokens for disconnected clients.
    pub fn sync_client_interests<D: 'static>(
        &mut self,
        handle: &LoopHandle<'_, D>,
        on_write_ready: impl Fn(&mut D) + Clone + 'static,
    ) {
        for client in &mut self.clients {
            if client.token.is_none() {
                continue;
            }
            let need_write = !client.write_queue.is_empty();
            if need_write && !client.want_write {
                if let Ok(dup_stream) = client.stream.try_clone() {
                    let source = Generic::new(dup_stream, Interest::WRITE, Mode::Level);
                    let cb = on_write_ready.clone();
                    if let Ok(wtok) = handle.insert_source(source, move |_, _, data| {
                        cb(data);
                        Ok(PostAction::Continue)
                    }) {
                        client.write_token = Some(wtok);
                        client.want_write = true;
                    }
                }
            } else if !need_write && client.want_write {
                if let Some(wtok) = client.write_token.take() {
                    handle.remove(wtok);
                }
                client.want_write = false;
            }
        }
    }

    /// Removes a disconnected client's `calloop` source tokens cleanly.
    fn unregister_client_tokens<D: 'static>(
        removed: &[IpcClient],
        handle: Option<&LoopHandle<'_, D>>,
    ) {
        if let Some(h) = handle {
            for c in removed {
                if let Some(tok) = c.token {
                    h.remove(tok);
                }
                if let Some(wtok) = c.write_token {
                    h.remove(wtok);
                }
            }
        }
    }

    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Polls all connected clients for incoming commands and flushes pending outgoing events.
    pub fn poll_io(&mut self) -> Vec<CompositorCommand> {
        self.poll_io_inner::<()>(None)
    }

    /// Polls all connected clients, unregisters dropped `calloop` sources, and syncs write interests.
    pub fn poll_io_with_handle<D: 'static>(
        &mut self,
        handle: &LoopHandle<'_, D>,
        on_write_ready: impl Fn(&mut D) + Clone + 'static,
    ) -> Vec<CompositorCommand> {
        let cmds = self.poll_io_inner(Some(handle));
        self.sync_client_interests(handle, on_write_ready);
        cmds
    }

    fn poll_io_inner<D: 'static>(
        &mut self,
        handle: Option<&LoopHandle<'_, D>>,
    ) -> Vec<CompositorCommand> {
        let mut cmds = std::mem::take(&mut self.pending_commands);
        let mut drop_ids = Vec::new();
        for client in &mut self.clients {
            match client.drain_commands() {
                Ok((mut client_cmds, eof)) => {
                    cmds.append(&mut client_cmds);
                    if eof {
                        drop_ids.push(client.id);
                        continue;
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
            let mut removed = Vec::new();
            let mut kept = Vec::with_capacity(self.clients.len());
            for c in self.clients.drain(..) {
                if drop_ids.contains(&c.id) {
                    removed.push(c);
                } else {
                    kept.push(c);
                }
            }
            self.clients = kept;
            Self::unregister_client_tokens(&removed, handle);
        }
        cmds
    }

    pub fn broadcast(&mut self, event: &CompositorEvent) {
        self.broadcast_inner::<()>(event, None);
    }

    pub fn broadcast_with_handle<D: 'static>(
        &mut self,
        event: &CompositorEvent,
        handle: &LoopHandle<'_, D>,
        on_write_ready: impl Fn(&mut D) + Clone + 'static,
    ) {
        self.broadcast_inner(event, Some(handle));
        self.sync_client_interests(handle, on_write_ready);
    }

    fn broadcast_inner<D: 'static>(
        &mut self,
        event: &CompositorEvent,
        handle: Option<&LoopHandle<'_, D>>,
    ) {
        if self.clients.is_empty() {
            return;
        }
        let Some(encoded) = encode_event_line(event) else {
            return;
        };
        let tag = CoalesceTag::from_event(event);
        let mut drop_ids = Vec::new();
        for client in &mut self.clients {
            if !client.queue_encoded(tag.clone(), Arc::clone(&encoded)) {
                tracing::warn!("IPC client {} queue saturated, disconnecting", client.id);
                drop_ids.push(client.id);
                continue;
            }
            if let Err(err) = client.flush_writes() {
                tracing::debug!("IPC client {} disconnected during broadcast: {err}", client.id);
                drop_ids.push(client.id);
            }
        }
        if !drop_ids.is_empty() {
            let mut removed = Vec::new();
            let mut kept = Vec::with_capacity(self.clients.len());
            for c in self.clients.drain(..) {
                if drop_ids.contains(&c.id) {
                    removed.push(c);
                } else {
                    kept.push(c);
                }
            }
            self.clients = kept;
            Self::unregister_client_tokens(&removed, handle);
        }
    }

    pub fn send_to(&mut self, client_id: u64, event: &CompositorEvent) {
        let Some(encoded) = encode_event_line(event) else {
            return;
        };
        let tag = CoalesceTag::from_event(event);
        if let Some(client) = self.clients.iter_mut().find(|c| c.id == client_id) {
            let _ = client.queue_encoded(tag, encoded);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_superseded_snapshots_and_enforces_byte_cap() {
        let (a, _b) = UnixStream::pair().expect("unix stream pair");
        let mut client = IpcClient::new(1, a);

        // Coalesce repeated Snapshots in-place when unsent (offset == 0).
        let snap1: Arc<[u8]> = Arc::from(vec![b'1'; 1024]);
        let snap2: Arc<[u8]> = Arc::from(vec![b'2'; 2048]);
        assert!(client.queue_encoded(CoalesceTag::Snapshot, snap1));
        assert!(client.queue_encoded(CoalesceTag::Snapshot, snap2));
        assert_eq!(client.write_queue.len(), 1);
        assert_eq!(client.queued_bytes, 2048);
        assert_eq!(client.write_queue[0].bytes[0], b'2');

        // Coalesce DockEdgeHover per monitor without disturbing different monitors.
        assert!(client.queue_encoded(
            CoalesceTag::DockEdgeHover("DP-1".into()),
            Arc::from(b"a\n".to_vec())
        ));
        assert!(client.queue_encoded(
            CoalesceTag::DockEdgeHover("DP-2".into()),
            Arc::from(b"b\n".to_vec())
        ));
        assert!(client.queue_encoded(
            CoalesceTag::DockEdgeHover("DP-1".into()),
            Arc::from(b"c\n".to_vec())
        ));
        assert_eq!(client.write_queue.len(), 3);

        // Byte cap strictly bounds queued_bytes <= MAX_CLIENT_QUEUE_BYTES.
        let big: Arc<[u8]> = Arc::from(vec![b'x'; 512 * 1024]);
        for _ in 0..16 {
            assert!(client.queue_encoded(CoalesceTag::Normal, Arc::clone(&big)));
            assert!(client.queued_bytes <= MAX_CLIENT_QUEUE_BYTES);
        }
    }
}
