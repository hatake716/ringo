//! cliamp の IPC ソケットとのやりとり。
//!
//! - 要求は 1 つにつき 1 本の接続を張る。
//! - 送る列は 3 つ (ordered / reads / catalog) に分ける。
//! - 状態 (status) は専用スレッドが専用接続で定期的に取る。
//! - 結果とイベントは必ず glib::idle_add_once で main loop に戻す。

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::common::{home_dir, log, monotonic_secs, Listeners};
use crate::protocol::{
    decode_response, encode_request, is_catalog_command, is_ordered_command, parse_status,
    Response, Status,
};

pub const STATE_TIMEOUT: f64 = 5.0;
pub const CATALOG_TIMEOUT: f64 = 130.0;
pub const CONNECT_TIMEOUT: f64 = 3.0;
pub const MAX_WORKERS: usize = 4;
pub const READ_WORKERS: usize = 2;

const URGENT_CATALOG: &[&str] = &[
    "load_provider",
    "playlist_add",
    "playlist_delete",
    "playlist_remove_track",
    "spotify_save",
    "save_playlist_to_library",
];

pub fn default_socket_path() -> String {
    if let Ok(override_path) = std::env::var("CLIAMP_MUSIC_SOCKET") {
        if !override_path.is_empty() {
            return override_path;
        }
    }
    format!("{}/.config/cliamp/cliamp.sock", home_dir())
}

pub fn default_timeout(cmd: &str) -> f64 {
    if cmd == "connect_spotify_playback" || cmd == "spotify_connect" {
        return 310.0;
    }
    if cmd == "spotify_cancel_connect" || cmd == "soloist_release" {
        return 10.0;
    }
    if is_catalog_command(cmd) {
        CATALOG_TIMEOUT
    } else {
        STATE_TIMEOUT
    }
}

pub struct LineConnection {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl LineConnection {
    pub fn connect(path: &str, _connect_timeout: f64) -> std::io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        Ok(Self {
            stream,
            buf: Vec::new(),
        })
    }

    pub fn call(&mut self, payload: &[u8], timeout: f64) -> std::io::Result<Vec<u8>> {
        let deadline = monotonic_secs() + timeout;
        let mut written = 0;
        while written < payload.len() {
            let rem = Self::remaining(deadline)?;
            self.stream.set_write_timeout(Some(rem))?;
            let n = self.stream.write(&payload[written..])?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "write zero",
                ));
            }
            written += n;
        }
        let mut search_from = 0;
        let mut chunk = vec![0u8; 65536];
        loop {
            if let Some(rel) = self.buf[search_from..].iter().position(|&b| b == b'\n') {
                let nl = search_from + rel;
                let line = self.buf[..nl].to_vec();
                self.buf.drain(..=nl);
                return Ok(line);
            }
            search_from = self.buf.len();
            let rem = Self::remaining(deadline)?;
            self.stream.set_read_timeout(Some(rem))?;
            let n = self.stream.read(&mut chunk)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "cliamp が応答の途中で接続を閉じました",
                ));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    fn remaining(deadline: f64) -> std::io::Result<Duration> {
        let rem = deadline - monotonic_secs();
        if rem <= 0.0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "時間切れ",
            ));
        }
        Ok(Duration::from_secs_f64(rem))
    }

    pub fn try_clone_shutdown(&self) -> Option<UnixStream> {
        self.stream.try_clone().ok()
    }
}

pub fn exchange(path: &str, payload: &[u8], timeout: f64) -> Response {
    let deadline = monotonic_secs() + timeout;
    let mut conn = match LineConnection::connect(path, CONNECT_TIMEOUT.min(timeout)) {
        Ok(c) => c,
        Err(exc) => {
            if exc.kind() == std::io::ErrorKind::TimedOut {
                return Response::offline("cliamp に接続できません (時間切れ)");
            }
            return Response::offline(format!("cliamp に接続できません ({exc})"));
        }
    };
    let rem = (deadline - monotonic_secs()).max(0.001);
    match conn.call(payload, rem) {
        Ok(line) => decode_response(&line),
        Err(exc) if exc.kind() == std::io::ErrorKind::TimedOut
            || exc.kind() == std::io::ErrorKind::WouldBlock =>
        {
            Response::timeout("cliamp の応答が時間内にありませんでした")
        }
        Err(exc) => Response::offline(format!("cliamp との接続が切れました ({exc})")),
    }
}

pub fn send_once(path: &str, cmd: &str, fields: Map<String, Value>, timeout: Option<f64>) -> Response {
    let payload = encode_request(cmd, fields);
    exchange(path, &payload, timeout.unwrap_or_else(|| default_timeout(cmd)))
}

pub fn is_ordered(cmd: &str, fields: &Map<String, Value>) -> bool {
    if !is_ordered_command(cmd) {
        return false;
    }
    if cmd == "device" {
        let name = fields
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("");
        return !name.eq_ignore_ascii_case("list");
    }
    true
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub commands: Vec<String>,
    pub eq_presets: Vec<String>,
}

struct JobState {
    started: AtomicBool,
    superseded: AtomicBool,
}

type MainCallback = Box<dyn FnOnce(Response) + 'static>;

/// Main-thread-only callback wrapped so worker can hand it back to glib::idle_add_once.
/// SAFETY: The inner closure is ONLY ever invoked or dropped on the GTK main thread.
struct MainThreadCallback(Option<MainCallback>);
unsafe impl Send for MainThreadCallback {}

impl MainThreadCallback {
    fn new(cb: MainCallback) -> Self {
        Self(Some(cb))
    }

    fn dispatch(self, response: Response) {
        glib::idle_add_once(move || {
            let mut this = self;
            if let Some(cb) = this.0.take() {
                cb(response);
            }
        });
    }
}

struct Job {
    priority: u8,
    seq: u64,
    payload: Vec<u8>,
    timeout: f64,
    submitted: f64,
    from_submit: bool,
    lane: Option<String>,
    state: Arc<JobState>,
    callback: Option<MainThreadCallback>,
}

impl PartialEq for Job {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}
impl Eq for Job {}
impl PartialOrd for Job {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Job {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap is max-heap; smaller priority / smaller seq should come first.
        other
            .priority
            .cmp(&self.priority)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct PoolInner {
    heap: BinaryHeap<Job>,
    workers: usize,
    idle: usize,
    seq: u64,
}

struct Pool {
    name: &'static str,
    max_workers: usize,
    fail_fast: bool,
    socket_path: String,
    lanes: Arc<Mutex<HashMap<String, Arc<JobState>>>>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    state: Arc<(Mutex<PoolInner>, Condvar)>,
}

impl Pool {
    fn new(
        name: &'static str,
        max_workers: usize,
        fail_fast: bool,
        socket_path: String,
        lanes: Arc<Mutex<HashMap<String, Arc<JobState>>>>,
        wake: Arc<(Mutex<bool>, Condvar)>,
    ) -> Self {
        Self {
            name,
            max_workers,
            fail_fast,
            socket_path,
            lanes,
            wake,
            state: Arc::new((
                Mutex::new(PoolInner {
                    heap: BinaryHeap::new(),
                    workers: 0,
                    idle: 0,
                    seq: 0,
                }),
                Condvar::new(),
            )),
        }
    }

    fn submit(&self, mut job: Job, priority: u8) {
        let mut guard = self.state.0.lock().unwrap();
        guard.seq += 1;
        job.priority = priority;
        job.seq = guard.seq;
        guard.heap.push(job);
        let need_worker = guard.heap.len() > guard.idle && guard.workers < self.max_workers;
        if need_worker {
            guard.workers += 1;
            guard.idle += 1;
            let state = Arc::clone(&self.state);
            let socket_path = self.socket_path.clone();
            let lanes = Arc::clone(&self.lanes);
            let wake = Arc::clone(&self.wake);
            let fail_fast = self.fail_fast;
            let name = self.name.to_string();
            let _ = thread::Builder::new().name(name).spawn(move || {
                Self::worker_loop(state, socket_path, lanes, wake, fail_fast);
            });
        }
        self.state.1.notify_one();
    }

    fn worker_loop(
        state: Arc<(Mutex<PoolInner>, Condvar)>,
        socket_path: String,
        lanes: Arc<Mutex<HashMap<String, Arc<JobState>>>>,
        wake: Arc<(Mutex<bool>, Condvar)>,
        fail_fast: bool,
    ) {
        loop {
            let job = {
                let mut guard = state.0.lock().unwrap();
                while guard.heap.is_empty() {
                    guard = state.1.wait(guard).unwrap();
                }
                guard.idle = guard.idle.saturating_sub(1);
                guard.heap.pop().unwrap()
            };

            let response = Self::run_job(&socket_path, &lanes, &wake, &job);
            let kind = response.kind.clone();
            if let Some(cb) = job.callback {
                cb.dispatch(response);
            }

            if fail_fast && (kind == "offline" || kind == "timeout") {
                loop {
                    let next = {
                        let mut guard = state.0.lock().unwrap();
                        guard.heap.pop()
                    };
                    let Some(rest) = next else {
                        break;
                    };
                    if let Some(cb) = rest.callback {
                        let failed = if kind == "offline" {
                            Response::offline("")
                        } else {
                            Response::timeout(
                                "前の操作に cliamp が応えなかったので送りませんでした",
                            )
                        };
                        cb.dispatch(failed);
                    }
                }
            }

            let mut guard = state.0.lock().unwrap();
            guard.idle += 1;
        }
    }

    fn run_job(
        socket_path: &str,
        lanes: &Arc<Mutex<HashMap<String, Arc<JobState>>>>,
        wake: &Arc<(Mutex<bool>, Condvar)>,
        job: &Job,
    ) -> Response {
        let superseded = {
            let mut map = lanes.lock().unwrap();
            job.state.started.store(true, AtomicOrdering::SeqCst);
            if let Some(ref lane) = job.lane {
                if let Some(cur) = map.get(lane) {
                    if Arc::ptr_eq(cur, &job.state) {
                        map.remove(lane);
                    }
                }
            }
            job.state.superseded.load(AtomicOrdering::SeqCst)
        };
        if superseded {
            return Response::cancelled("");
        }
        let mut timeout = job.timeout;
        if job.from_submit {
            timeout -= monotonic_secs() - job.submitted;
            if timeout <= 0.0 {
                return Response::timeout("cliamp への要求が待ちきれませんでした");
            }
        }
        let response = exchange(socket_path, &job.payload, timeout);
        if response.kind == "offline" {
            let (lock, cvar) = &**wake;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        response
    }
}

struct SharedPollState {
    poll_interval_ms: AtomicU64,
    stopping: AtomicBool,
    probe_requested: AtomicBool,
    last_status_seq: AtomicU64,
    wake: Arc<(Mutex<bool>, Condvar)>,
    active_conn: Mutex<Option<UnixStream>>,
}

struct ClientInner {
    socket_path: String,
    connected: bool,
    api: i64,
    capabilities: Capabilities,
    ordered: Pool,
    reads: Pool,
    catalog: Pool,
    lanes: Arc<Mutex<HashMap<String, Arc<JobState>>>>,
    poll: Arc<SharedPollState>,
    poll_thread: Option<thread::JoinHandle<()>>,
    connection_listeners: Listeners<dyn Fn(bool)>,
    status_listeners: Listeners<dyn Fn(&Status)>,
}

#[derive(Clone)]
pub struct CliampClient {
    inner: Rc<std::cell::RefCell<ClientInner>>,
}

impl CliampClient {
    pub fn new(socket_path: Option<String>) -> Self {
        let socket_path = socket_path.unwrap_or_else(default_socket_path);
        let lanes = Arc::new(Mutex::new(HashMap::new()));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let ordered = Pool::new(
            "cliamp-ordered",
            1,
            true,
            socket_path.clone(),
            Arc::clone(&lanes),
            Arc::clone(&wake),
        );
        let reads = Pool::new(
            "cliamp-read",
            READ_WORKERS,
            false,
            socket_path.clone(),
            Arc::clone(&lanes),
            Arc::clone(&wake),
        );
        let catalog = Pool::new(
            "cliamp-request",
            MAX_WORKERS,
            false,
            socket_path.clone(),
            Arc::clone(&lanes),
            Arc::clone(&wake),
        );
        let poll = Arc::new(SharedPollState {
            poll_interval_ms: AtomicU64::new(400),
            stopping: AtomicBool::new(false),
            probe_requested: AtomicBool::new(false),
            last_status_seq: AtomicU64::new(0),
            wake,
            active_conn: Mutex::new(None),
        });
        Self {
            inner: Rc::new(std::cell::RefCell::new(ClientInner {
                socket_path,
                connected: false,
                api: 0,
                capabilities: Capabilities::default(),
                ordered,
                reads,
                catalog,
                lanes,
                poll,
                poll_thread: None,
                connection_listeners: Listeners::default(),
                status_listeners: Listeners::default(),
            })),
        }
    }

    pub fn socket_path(&self) -> String {
        self.inner.borrow().socket_path.clone()
    }

    pub fn connected(&self) -> bool {
        self.inner.borrow().connected
    }

    pub fn api(&self) -> i64 {
        self.inner.borrow().api
    }

    pub fn capabilities(&self) -> Capabilities {
        self.inner.borrow().capabilities.clone()
    }

    pub fn last_status_seq(&self) -> u64 {
        self.inner
            .borrow()
            .poll
            .last_status_seq
            .load(AtomicOrdering::SeqCst)
    }

    pub fn connect_connection_changed<F: Fn(bool) + 'static>(&self, f: F) -> u64 {
        self.inner
            .borrow_mut()
            .connection_listeners
            .add(Box::new(f))
    }

    pub fn connect_status<F: Fn(&Status) + 'static>(&self, f: F) -> u64 {
        self.inner.borrow_mut().status_listeners.add(Box::new(f))
    }

    pub fn request(
        &self,
        cmd: &str,
        fields: Map<String, Value>,
        timeout: Option<f64>,
        lane: Option<&str>,
        callback: Option<Box<dyn FnOnce(Response) + 'static>>,
    ) {
        let timeout = timeout.unwrap_or_else(|| default_timeout(cmd));
        let catalog = is_catalog_command(cmd);
        let ordered = !catalog && is_ordered(cmd, &fields);
        let payload = encode_request(cmd, fields);
        let job_state = Arc::new(JobState {
            started: AtomicBool::new(false),
            superseded: AtomicBool::new(false),
        });
        let lane_str = if catalog {
            lane.map(|s| s.to_string())
        } else {
            None
        };
        let job = Job {
            priority: 0,
            seq: 0,
            payload,
            timeout,
            submitted: monotonic_secs(),
            from_submit: !catalog,
            lane: lane_str.clone(),
            state: Arc::clone(&job_state),
            callback: callback.map(MainThreadCallback::new),
        };
        let inner = self.inner.borrow();
        if catalog {
            if let Some(ref l) = lane_str {
                let mut map = inner.lanes.lock().unwrap();
                if let Some(prev) = map.get(l) {
                    if !prev.started.load(AtomicOrdering::SeqCst) {
                        prev.superseded.store(true, AtomicOrdering::SeqCst);
                    }
                }
                map.insert(l.clone(), job_state);
            }
            let prio = if URGENT_CATALOG.contains(&cmd) { 0 } else { 1 };
            inner.catalog.submit(job, prio);
        } else if ordered {
            inner.ordered.submit(job, 0);
        } else {
            inner.reads.submit(job, 0);
        }
    }

    pub fn start(&self) {
        let mut inner = self.inner.borrow_mut();
        if inner.poll_thread.is_some() {
            return;
        }
        inner.poll.stopping.store(false, AtomicOrdering::SeqCst);
        let socket_path = inner.socket_path.clone();
        let poll = Arc::clone(&inner.poll);
        let weak = Rc::downgrade(&self.inner);
        // SAFETY: weak is only upgraded inside glib::idle_add_once on the main thread.
        struct SendWeak(std::rc::Weak<std::cell::RefCell<ClientInner>>);
        unsafe impl Send for SendWeak {}
        unsafe impl Sync for SendWeak {}
        let weak_holder = Arc::new(SendWeak(weak));

        let handle = thread::Builder::new()
            .name("cliamp-status".to_string())
            .spawn(move || {
                Self::poll_loop(socket_path, poll, move |ev| {
                    let holder = Arc::clone(&weak_holder);
                    glib::idle_add_once(move || {
                        let Some(rc) = holder.0.upgrade() else {
                            return;
                        };
                        match ev {
                            PollEvent::Connection {
                                connected,
                                api,
                                caps,
                                force,
                            } => {
                                let should_emit = {
                                    let mut st = rc.borrow_mut();
                                    let mut changed = force || connected != st.connected;
                                    st.connected = connected;
                                    if let Some(a) = api {
                                        let c = caps.unwrap_or_default();
                                        if a != st.api || c != st.capabilities {
                                            changed = true;
                                        }
                                        st.api = a;
                                        st.capabilities = c;
                                    }
                                    changed
                                };
                                if should_emit {
                                    Self::emit_connection(&rc, connected);
                                }
                            }
                            PollEvent::Status(status) => {
                                Self::emit_status(&rc, &status);
                            }
                        }
                    });
                });
            })
            .ok();
        inner.poll_thread = handle;
    }

    fn emit_connection(rc: &Rc<std::cell::RefCell<ClientInner>>, connected: bool) {
        let cbs = rc.borrow().connection_listeners.snapshot();
        for cb in cbs {
            cb(connected);
        }
    }

    fn emit_status(rc: &Rc<std::cell::RefCell<ClientInner>>, status: &Status) {
        let cbs = rc.borrow().status_listeners.snapshot();
        for cb in cbs {
            cb(status);
        }
    }

    pub fn stop(&self) {
        let handle = {
            let mut inner = self.inner.borrow_mut();
            inner.poll.stopping.store(true, AtomicOrdering::SeqCst);
            {
                let (lock, cvar) = &*inner.poll.wake;
                *lock.lock().unwrap() = true;
                cvar.notify_all();
            }
            if let Some(stream) = inner.poll.active_conn.lock().unwrap().take() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            inner.poll_thread.take()
        };
        if let Some(h) = handle {
            let _ = h.join();
        }
    }

    pub fn set_poll_interval(&self, seconds: f64) {
        let clamped = seconds.clamp(0.05, 10.0);
        let ms = (clamped * 1000.0) as u64;
        let inner = self.inner.borrow();
        let prev = inner
            .poll
            .poll_interval_ms
            .swap(ms, AtomicOrdering::SeqCst);
        if prev != ms {
            let (lock, cvar) = &*inner.poll.wake;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
    }

    pub fn poll_now(&self) {
        let inner = self.inner.borrow();
        let (lock, cvar) = &*inner.poll.wake;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

    pub fn probe(&self) {
        let inner = self.inner.borrow();
        inner
            .poll
            .probe_requested
            .store(true, AtomicOrdering::SeqCst);
        let (lock, cvar) = &*inner.poll.wake;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

    fn sleep_wake(wake: &Arc<(Mutex<bool>, Condvar)>, seconds: f64) {
        let (lock, cvar) = &**wake;
        let mut flag = lock.lock().unwrap();
        if !*flag {
            let (g, _) = cvar
                .wait_timeout(flag, Duration::from_secs_f64(seconds.max(0.01)))
                .unwrap();
            flag = g;
        }
        *flag = false;
    }

    fn probe_on(conn: &mut LineConnection) -> std::io::Result<(i64, Capabilities)> {
        let line = conn.call(&encode_request("capabilities", Map::new()), STATE_TIMEOUT)?;
        let resp = decode_response(&line);
        if !resp.ok {
            return Ok((0, Capabilities::default()));
        }
        let commands = resp
            .data
            .get("commands")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let eq_presets = resp
            .data
            .get("eq_presets")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let api = resp
            .data
            .get("api")
            .and_then(Value::as_i64)
            .filter(|&n| n > 0)
            .unwrap_or(1);
        Ok((api, Capabilities { commands, eq_presets }))
    }

    fn poll_loop<F: Fn(PollEvent)>(socket_path: String, poll: Arc<SharedPollState>, emit: F) {
        let mut backoff = 1.0_f64;
        let mut conn: Option<LineConnection> = None;
        let mut seq: u64 = 0;
        let mut announced: Option<bool> = None;
        let status_payload = encode_request("status", Map::new());

        while !poll.stopping.load(AtomicOrdering::SeqCst) {
            let mut fresh = false;
            if conn.is_none() {
                match LineConnection::connect(&socket_path, CONNECT_TIMEOUT) {
                    Ok(mut c) => {
                        *poll.active_conn.lock().unwrap() = c.try_clone_shutdown();
                        match Self::probe_on(&mut c) {
                            Ok((api, caps)) => {
                                poll.probe_requested.store(false, AtomicOrdering::SeqCst);
                                conn = Some(c);
                                fresh = true;
                                let force = announced.is_none();
                                announced = Some(true);
                                emit(PollEvent::Connection {
                                    connected: true,
                                    api: Some(api),
                                    caps: Some(caps),
                                    force,
                                });
                            }
                            Err(_) => {
                                *poll.active_conn.lock().unwrap() = None;
                                if poll.stopping.load(AtomicOrdering::SeqCst) {
                                    break;
                                }
                                if announced != Some(false) {
                                    let force = announced.is_none();
                                    announced = Some(false);
                                    emit(PollEvent::Connection {
                                        connected: false,
                                        api: None,
                                        caps: None,
                                        force,
                                    });
                                }
                                Self::sleep_wake(&poll.wake, backoff);
                                backoff = (backoff * 2.0).min(5.0);
                                continue;
                            }
                        }
                    }
                    Err(_) => {
                        if poll.stopping.load(AtomicOrdering::SeqCst) {
                            break;
                        }
                        if announced != Some(false) {
                            let force = announced.is_none();
                            announced = Some(false);
                            emit(PollEvent::Connection {
                                connected: false,
                                api: None,
                                caps: None,
                                force,
                            });
                        }
                        Self::sleep_wake(&poll.wake, backoff);
                        backoff = (backoff * 2.0).min(5.0);
                        continue;
                    }
                }
            }

            let c = conn.as_mut().unwrap();
            if poll.probe_requested.swap(false, AtomicOrdering::SeqCst) {
                if let Ok((api, caps)) = Self::probe_on(c) {
                    emit(PollEvent::Connection {
                        connected: true,
                        api: Some(api),
                        caps: Some(caps),
                        force: false,
                    });
                }
            }

            seq += 1;
            poll.last_status_seq.store(seq, AtomicOrdering::SeqCst);
            match c.call(&status_payload, STATE_TIMEOUT) {
                Ok(line) => {
                    let received = monotonic_secs();
                    backoff = 1.0;
                    let resp = decode_response(&line);
                    if resp.ok {
                        let mut st = parse_status(&resp.data);
                        st.seq = seq;
                        st.stamp = received;
                        emit(PollEvent::Status(st));
                    }
                    let interval =
                        poll.poll_interval_ms.load(AtomicOrdering::SeqCst) as f64 / 1000.0;
                    Self::sleep_wake(&poll.wake, interval);
                }
                Err(exc)
                    if exc.kind() == std::io::ErrorKind::TimedOut
                        || exc.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    conn = None;
                    *poll.active_conn.lock().unwrap() = None;
                    continue;
                }
                Err(exc) => {
                    log(&format!("status 接続が切れました: {exc}"));
                    conn = None;
                    *poll.active_conn.lock().unwrap() = None;
                    if poll.stopping.load(AtomicOrdering::SeqCst) {
                        break;
                    }
                    if announced != Some(false) {
                        let force = announced.is_none();
                        announced = Some(false);
                        emit(PollEvent::Connection {
                            connected: false,
                            api: None,
                            caps: None,
                            force,
                        });
                    }
                    if fresh {
                        Self::sleep_wake(&poll.wake, backoff);
                        backoff = (backoff * 2.0).min(5.0);
                    }
                    continue;
                }
            }
        }
        *poll.active_conn.lock().unwrap() = None;
    }
}

enum PollEvent {
    Connection {
        connected: bool,
        api: Option<i64>,
        caps: Option<Capabilities>,
        force: bool,
    },
    Status(Status),
}
