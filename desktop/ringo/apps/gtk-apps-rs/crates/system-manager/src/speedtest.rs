//! Bounded Cloudflare HTTPS throughput estimate matching `speedtest.py`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gio::prelude::*;

pub const HOST: &str = "speed.cloudflare.com";
pub const BASE_URL: &str = "https://speed.cloudflare.com";
pub const MAX_DOWNLOAD_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_UPLOAD_BYTES: usize = 6 * 1024 * 1024;
pub const CHUNK_BYTES: usize = 64 * 1024;
pub const IO_TIMEOUT_SECONDS: u32 = 5;
pub const MAX_DURATION_SECONDS: f64 = 90.0;
pub const LATENCY_SAMPLES: usize = 4;

#[derive(Debug, Clone)]
pub struct SpeedResult {
    pub status: String,
    pub partial: bool,
    pub error: Option<String>,
    pub download_mbps: Option<f64>,
    pub upload_mbps: Option<f64>,
    pub latency_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub latency_samples_ms: Vec<f64>,
    pub download_bytes: usize,
    pub upload_bytes: usize,
    pub upload_confirmed_bytes: usize,
    pub duration_s: f64,
    pub server: String,
    pub server_colo: Option<String>,
    pub url: String,
    pub completed_at: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct SpeedProgress {
    pub message: String,
    pub progress: f64,
}

#[derive(Debug)]
pub enum ConnErr {
    Cancelled,
    Timeout,
    Tls,
    Io(String),
    Measure(String),
}

pub struct HttpResponseHead {
    pub status: u16,
    pub headers: HashMap<String, String>,
}

pub trait HttpConn {
    fn send_get(&mut self, path: &str) -> Result<HttpResponseHead, ConnErr>;
    fn start_post(&mut self, path: &str, content_length: usize) -> Result<(), ConnErr>;
    fn send_post_chunk(&mut self, chunk: &[u8]) -> Result<(), ConnErr>;
    fn finish_post(&mut self) -> Result<HttpResponseHead, ConnErr>;
    fn read_body(&mut self, max_bytes: usize) -> Result<Vec<u8>, ConnErr>;
    fn close(&mut self);
}

pub struct GioTlsConn {
    stream: gio::IOStream,
    cancellable: gio::Cancellable,
    rx_buf: Vec<u8>,
    rx_pos: usize,
    body_remaining: Option<usize>,
}

impl GioTlsConn {
    pub fn connect(cancel: &Arc<AtomicBool>, cancellable: &gio::Cancellable) -> Result<Self, ConnErr> {
        if cancel.load(Ordering::Acquire) {
            return Err(ConnErr::Cancelled);
        }
        let client = gio::SocketClient::new();
        client.set_tls(true);
        client.set_timeout(IO_TIMEOUT_SECONDS);
        let conn = client
            .connect_to_host(HOST, 443, Some(cancellable))
            .map_err(|e| {
                if cancel.load(Ordering::Acquire) || e.matches(gio::IOErrorEnum::Cancelled) {
                    ConnErr::Cancelled
                } else if e.matches(gio::IOErrorEnum::TimedOut) {
                    ConnErr::Timeout
                } else if e.message().to_ascii_lowercase().contains("tls")
                    || e.message().to_ascii_lowercase().contains("certificate")
                {
                    ConnErr::Tls
                } else {
                    ConnErr::Io(e.message().to_string())
                }
            })?;
        Ok(Self {
            stream: conn.upcast(),
            cancellable: cancellable.clone(),
            rx_buf: Vec::with_capacity(8192),
            rx_pos: 0,
            body_remaining: None,
        })
    }

    fn write_all(&self, mut data: &[u8]) -> Result<(), ConnErr> {
        let out = self.stream.output_stream();
        while !data.is_empty() {
            let n = out
                .write(data, Some(&self.cancellable))
                .map_err(|e| Self::map_err(&e))?;
            if n <= 0 {
                return Err(ConnErr::Io("connection closed during write".into()));
            }
            data = &data[(n as usize)..];
        }
        Ok(())
    }

    fn map_err(e: &glib::Error) -> ConnErr {
        if e.matches(gio::IOErrorEnum::Cancelled) {
            ConnErr::Cancelled
        } else if e.matches(gio::IOErrorEnum::TimedOut) {
            ConnErr::Timeout
        } else {
            ConnErr::Io(e.message().to_string())
        }
    }

    fn read_response_head(&mut self) -> Result<HttpResponseHead, ConnErr> {
        let inp = self.stream.input_stream();
        if self.rx_pos >= self.rx_buf.len() {
            self.rx_buf.clear();
            self.rx_pos = 0;
        }
        let mut raw = self.rx_buf[self.rx_pos..].to_vec();
        self.rx_buf.clear();
        self.rx_pos = 0;

        let hdr_end = loop {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            if raw.len() > 64 * 1024 {
                return Err(ConnErr::Measure("HTTP ヘッダーが大きすぎます".into()));
            }
            let mut tmp = [0u8; 4096];
            let n = inp
                .read(&mut tmp, Some(&self.cancellable))
                .map_err(|e| Self::map_err(&e))?;
            if n == 0 {
                return Err(ConnErr::Io("サーバーから応答がなく切断されました".into()));
            }
            raw.extend_from_slice(&tmp[..n]);
        };

        let left = raw[hdr_end + 4..].to_vec();
        self.rx_buf = left;
        self.rx_pos = 0;

        let head_str = String::from_utf8_lossy(&raw[..hdr_end]);
        let mut lines = head_str.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| ConnErr::Measure("不正な HTTP ステータスです".into()))?;
        let mut headers = HashMap::new();
        for l in lines {
            if let Some((k, v)) = l.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        self.body_remaining = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok());
        Ok(HttpResponseHead { status, headers })
    }
}

impl HttpConn for GioTlsConn {
    fn send_get(&mut self, path: &str) -> Result<HttpResponseHead, ConnErr> {
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: NetworkSecurity/1.0\r\nAccept-Encoding: identity\r\nCache-Control: no-cache, no-store\r\n\r\n"
        );
        self.write_all(req.as_bytes())?;
        self.read_response_head()
    }

    fn start_post(&mut self, path: &str, content_length: usize) -> Result<(), ConnErr> {
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: NetworkSecurity/1.0\r\nAccept-Encoding: identity\r\nCache-Control: no-cache, no-store\r\nContent-Type: application/octet-stream\r\nContent-Length: {content_length}\r\n\r\n"
        );
        self.write_all(req.as_bytes())
    }

    fn send_post_chunk(&mut self, chunk: &[u8]) -> Result<(), ConnErr> {
        self.write_all(chunk)
    }

    fn finish_post(&mut self) -> Result<HttpResponseHead, ConnErr> {
        self.read_response_head()
    }

    fn read_body(&mut self, max_bytes: usize) -> Result<Vec<u8>, ConnErr> {
        if max_bytes == 0 {
            return Ok(Vec::new());
        }
        if self.rx_pos < self.rx_buf.len() {
            let take = (self.rx_buf.len() - self.rx_pos).min(max_bytes);
            let slice = self.rx_buf[self.rx_pos..self.rx_pos + take].to_vec();
            self.rx_pos += take;
            if self.rx_pos == self.rx_buf.len() {
                self.rx_buf.clear();
                self.rx_pos = 0;
            }
            if let Some(rem) = self.body_remaining.as_mut() {
                *rem = rem.saturating_sub(take);
            }
            return Ok(slice);
        }
        let limit = match self.body_remaining {
            Some(0) => return Ok(Vec::new()),
            Some(rem) => max_bytes.min(rem),
            None => max_bytes,
        };
        let mut buf = vec![0u8; limit];
        let n = self
            .stream
            .input_stream()
            .read(&mut buf, Some(&self.cancellable))
            .map_err(|e| Self::map_err(&e))?;
        if let Some(rem) = self.body_remaining.as_mut() {
            *rem = rem.saturating_sub(n);
        }
        buf.truncate(n);
        Ok(buf)
    }

    fn close(&mut self) {
        let _ = self.stream.close(None::<&gio::Cancellable>);
    }
}

fn check_head_ok(head: &HttpResponseHead) -> Result<(), ConnErr> {
    if head.status != 200 {
        return Err(ConnErr::Measure(format!(
            "測定サーバーが HTTP {} を返しました",
            head.status
        )));
    }
    Ok(())
}

fn response_count(head: &HttpResponseHead, name: &str) -> Result<usize, ConnErr> {
    let key = name.to_ascii_lowercase();
    let Some(val) = head.headers.get(&key) else {
        return Err(ConnErr::Measure(format!("サーバーの確認情報（{name}）がありません")));
    };
    val.parse::<usize>()
        .map_err(|_| ConnErr::Measure(format!("サーバーの確認情報（{name}）が不正です")))
}

fn extract_colo(head: &HttpResponseHead) -> Option<String> {
    head.headers
        .get("cf-meta-colo")
        .or_else(|| head.headers.get("colo"))
        .filter(|s| !s.is_empty())
        .cloned()
}

fn check_deadline(cancel: &AtomicBool, deadline: Instant) -> Result<(), ConnErr> {
    if cancel.load(Ordering::Acquire) {
        return Err(ConnErr::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(ConnErr::Measure(
            "測定の制限時間（90秒）を超えました".into(),
        ));
    }
    Ok(())
}

pub fn run_test(
    progress: Option<&dyn Fn(SpeedProgress)>,
    cancel: Arc<AtomicBool>,
    cancellable: gio::Cancellable,
) -> SpeedResult {
    let cancel_watch = cancel.clone();
    let canc_watch = cancellable.clone();
    let watch_stop = Arc::new(AtomicBool::new(false));
    let ws = watch_stop.clone();
    let watcher = std::thread::spawn(move || {
        while !ws.load(Ordering::Acquire) {
            if cancel_watch.load(Ordering::Acquire) {
                canc_watch.cancel();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });

    let res = run_test_with(
        progress,
        &cancel,
        Duration::from_secs_f64(MAX_DURATION_SECONDS),
        &|| {
            let conn = GioTlsConn::connect(&cancel, &cancellable)?;
            Ok(Box::new(conn))
        },
        &mut Instant::now,
    );
    watch_stop.store(true, Ordering::Release);
    let _ = watcher.join();
    res
}

pub fn run_test_with(
    progress: Option<&dyn Fn(SpeedProgress)>,
    cancel: &AtomicBool,
    max_duration: Duration,
    connect_fn: &dyn Fn() -> Result<Box<dyn HttpConn>, ConnErr>,
    now_fn: &mut dyn FnMut() -> Instant,
) -> SpeedResult {
    let started = now_fn();
    let deadline = started + max_duration;

    let mut result = SpeedResult {
        status: "running".into(),
        partial: false,
        error: None,
        download_mbps: None,
        upload_mbps: None,
        latency_ms: None,
        jitter_ms: None,
        latency_samples_ms: Vec::new(),
        download_bytes: 0,
        upload_bytes: 0,
        upload_confirmed_bytes: 0,
        duration_s: 0.0,
        server: "Cloudflare".into(),
        server_colo: None,
        url: BASE_URL.into(),
        completed_at: None,
    };

    let emit = |message: &str, frac: f64| {
        if let Some(cb) = progress {
            cb(SpeedProgress {
                message: message.into(),
                progress: frac.clamp(0.0, 1.0),
            });
        }
    };

    let mut conn: Option<Box<dyn HttpConn>> = None;

    let outcome: Result<(), ConnErr> = (|| {
        emit("HTTPSの応答時間を測定しています", 0.0);
        check_deadline(cancel, deadline)?;
        let c = connect_fn()?;
        conn = Some(c);
        check_deadline(cancel, deadline)?;

        let c_ref = conn.as_mut().unwrap();
        for idx in 0..=LATENCY_SAMPLES {
            check_deadline(cancel, deadline)?;
            let tick = now_fn();
            let head = c_ref.send_get("/__down?bytes=0")?;
            check_head_ok(&head)?;
            if let Some(colo) = extract_colo(&head) {
                result.server_colo = Some(colo);
            }
            if head.headers.contains_key("content-length") && response_count(&head, "Content-Length")? != 0 {
                return Err(ConnErr::Measure("応答時間テストに予期しない本文が含まれています".into()));
            }
            if !c_ref.read_body(1)?.is_empty() {
                return Err(ConnErr::Measure("応答時間テストに予期しない本文が含まれています".into()));
            }
            let elapsed_ms = now_fn().saturating_duration_since(tick).as_secs_f64() * 1000.0;
            if idx > 0 {
                result.latency_samples_ms.push(elapsed_ms);
            }
            emit(
                &format!("応答時間 {idx}/{LATENCY_SAMPLES}"),
                0.15 * ((idx + 1) as f64) / ((LATENCY_SAMPLES + 1) as f64),
            );
        }

        let mut sorted = result.latency_samples_ms.clone();
        sorted.sort_by(f64::total_cmp);
        let n = sorted.len();
        result.latency_ms = Some(if n % 2 == 1 {
            sorted[n / 2]
        } else {
            (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
        });
        let diffs: Vec<f64> = result
            .latency_samples_ms
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .collect();
        result.jitter_ms = Some(diffs.iter().sum::<f64>() / (diffs.len().max(1) as f64));

        check_deadline(cancel, deadline)?;
        emit("ダウンロードを測定しています（24 MiB）", 0.15);
        let tick = now_fn();
        let dl_head = c_ref.send_get(&format!("/__down?bytes={MAX_DOWNLOAD_BYTES}"))?;
        check_head_ok(&dl_head)?;
        if let Some(colo) = extract_colo(&dl_head) {
            result.server_colo = Some(colo);
        }
        let enc = dl_head
            .headers
            .get("content-encoding")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "identity".into());
        if enc != "" && enc != "identity" {
            return Err(ConnErr::Measure("圧縮された応答のため通信速度を計算できません".into()));
        }
        if response_count(&dl_head, "Content-Length")? != MAX_DOWNLOAD_BYTES {
            return Err(ConnErr::Measure("ダウンロードの応答サイズが要求した24 MiBと一致しません".into()));
        }
        while result.download_bytes < MAX_DOWNLOAD_BYTES {
            check_deadline(cancel, deadline)?;
            let rem = MAX_DOWNLOAD_BYTES - result.download_bytes;
            let data = c_ref.read_body(CHUNK_BYTES.min(rem))?;
            if data.is_empty() {
                return Err(ConnErr::Measure("ダウンロードが途中で終了しました".into()));
            }
            result.download_bytes += data.len();
            emit(
                "ダウンロードを測定しています",
                0.15 + 0.5 * (result.download_bytes as f64) / (MAX_DOWNLOAD_BYTES as f64),
            );
        }
        let elapsed_dl = now_fn().saturating_duration_since(tick).as_secs_f64();
        if elapsed_dl <= 0.0 {
            return Err(ConnErr::Measure("測定時間が短すぎます".into()));
        }
        result.download_mbps = Some((MAX_DOWNLOAD_BYTES as f64) * 8.0 / elapsed_dl / 1_000_000.0);

        check_deadline(cancel, deadline)?;
        emit("アップロードを測定しています（生成データ6 MiB）", 0.65);
        let mut payload = vec![0u8; MAX_UPLOAD_BYTES];
        // Fresh pseudo-random bytes in memory without touching disk/user files.
        let mut seed = now_fn().elapsed().as_nanos() as u64 ^ 0x9e37_79b9_7f4a_7c15;
        for chunk in payload.chunks_mut(8) {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let bytes = seed.to_le_bytes();
            let k = chunk.len();
            chunk.copy_from_slice(&bytes[..k]);
        }
        check_deadline(cancel, deadline)?;
        let tick_up = now_fn();
        c_ref.start_post("/__up", MAX_UPLOAD_BYTES)?;
        while result.upload_bytes < MAX_UPLOAD_BYTES {
            check_deadline(cancel, deadline)?;
            let off = result.upload_bytes;
            let end = (off + CHUNK_BYTES).min(MAX_UPLOAD_BYTES);
            c_ref.send_post_chunk(&payload[off..end])?;
            result.upload_bytes += end - off;
            emit(
                "アップロードを測定しています",
                0.65 + 0.3 * (result.upload_bytes as f64) / (MAX_UPLOAD_BYTES as f64),
            );
        }
        let up_head = c_ref.finish_post()?;
        check_head_ok(&up_head)?;
        if let Some(colo) = extract_colo(&up_head) {
            result.server_colo = Some(colo);
        }
        let ack = response_count(&up_head, "cf-meta-upload-bytes")?;
        result.upload_confirmed_bytes = ack;
        if ack != MAX_UPLOAD_BYTES {
            return Err(ConnErr::Measure("サーバーが確認したアップロード量が6 MiBと一致しません".into()));
        }
        if response_count(&up_head, "Content-Length")? != 0 || !c_ref.read_body(1)?.is_empty() {
            return Err(ConnErr::Measure("アップロードの応答形式を確認できません".into()));
        }
        check_deadline(cancel, deadline)?;
        let elapsed_up = now_fn().saturating_duration_since(tick_up).as_secs_f64();
        if elapsed_up <= 0.0 {
            return Err(ConnErr::Measure("測定時間が短すぎます".into()));
        }
        result.upload_mbps = Some((MAX_UPLOAD_BYTES as f64) * 8.0 / elapsed_up / 1_000_000.0);
        Ok(())
    })();

    if let Some(mut c) = conn {
        c.close();
    }

    match outcome {
        Ok(()) => {
            result.status = "complete".into();
        }
        Err(ConnErr::Cancelled) => {
            result.status = "cancelled".into();
            result.error = Some("測定を中止しました".into());
        }
        Err(e) => {
            if cancel.load(Ordering::Acquire) {
                result.status = "cancelled".into();
                result.error = Some("測定を中止しました".into());
            } else {
                result.status = "error".into();
                result.error = Some(match e {
                    ConnErr::Timeout => "測定サーバーから5秒以内に応答がありませんでした".into(),
                    ConnErr::Tls => "測定サーバーのTLS接続を確認できませんでした".into(),
                    ConnErr::Measure(m) => m,
                    ConnErr::Io(m) => format!("通信エラー: {m}"),
                    ConnErr::Cancelled => "測定を中止しました".into(),
                });
            }
        }
    }

    result.duration_s = now_fn().saturating_duration_since(started).as_secs_f64();
    result.completed_at = Some(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
    );
    result.partial = result.status != "complete"
        && (result.latency_ms.is_some() || result.download_mbps.is_some() || result.upload_mbps.is_some());

    let msg = if result.status == "complete" {
        "測定が完了しました"
    } else {
        result.error.as_deref().unwrap_or("測定を中止しました")
    };
    emit(msg, 1.0);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    struct FakeResp {
        status: u16,
        headers: HashMap<String, String>,
        remaining: usize,
    }

    impl FakeResp {
        fn new(status: u16, size: usize, extra: &[(&str, &str)], truncate_at: Option<usize>) -> Self {
            let mut headers = HashMap::new();
            headers.insert("content-length".into(), size.to_string());
            headers.insert("cf-meta-colo".into(), "TEST".into());
            for (k, v) in extra {
                headers.insert(k.to_ascii_lowercase(), (*v).to_string());
            }
            let remaining = truncate_at.map_or(size, |t| size.min(t));
            Self {
                status,
                headers,
                remaining,
            }
        }
    }

    struct FakeState {
        responses: VecDeque<FakeResp>,
        current: Option<FakeResp>,
        requests: Vec<(String, String)>,
        sent: usize,
        closed: bool,
    }

    struct FakeConn(Rc<RefCell<FakeState>>);

    impl FakeConn {
        fn new(dl: FakeResp, ul: FakeResp) -> (Self, Rc<RefCell<FakeState>>) {
            let mut responses = VecDeque::new();
            for _ in 0..=LATENCY_SAMPLES {
                responses.push_back(FakeResp::new(200, 0, &[], None));
            }
            responses.push_back(dl);
            responses.push_back(ul);
            let st = Rc::new(RefCell::new(FakeState {
                responses,
                current: None,
                requests: Vec::new(),
                sent: 0,
                closed: false,
            }));
            (Self(st.clone()), st)
        }
    }

    impl HttpConn for FakeConn {
        fn send_get(&mut self, path: &str) -> Result<HttpResponseHead, ConnErr> {
            let mut st = self.0.borrow_mut();
            st.requests.push(("GET".into(), path.into()));
            let resp = st.responses.pop_front().unwrap();
            let head = HttpResponseHead {
                status: resp.status,
                headers: resp.headers.clone(),
            };
            st.current = Some(resp);
            Ok(head)
        }

        fn start_post(&mut self, path: &str, _content_length: usize) -> Result<(), ConnErr> {
            self.0.borrow_mut().requests.push(("POST".into(), path.into()));
            Ok(())
        }

        fn send_post_chunk(&mut self, chunk: &[u8]) -> Result<(), ConnErr> {
            self.0.borrow_mut().sent += chunk.len();
            Ok(())
        }

        fn finish_post(&mut self) -> Result<HttpResponseHead, ConnErr> {
            let mut st = self.0.borrow_mut();
            let resp = st.responses.pop_front().unwrap();
            let head = HttpResponseHead {
                status: resp.status,
                headers: resp.headers.clone(),
            };
            st.current = Some(resp);
            Ok(head)
        }

        fn read_body(&mut self, max_bytes: usize) -> Result<Vec<u8>, ConnErr> {
            let mut st = self.0.borrow_mut();
            let cur = st.current.as_mut().unwrap();
            let n = max_bytes.min(cur.remaining);
            cur.remaining -= n;
            Ok(vec![b'x'; n])
        }

        fn close(&mut self) {
            self.0.borrow_mut().closed = true;
        }
    }

    fn run_fake(dl: FakeResp, ul: FakeResp, cancel: &AtomicBool, on_prog: Option<&dyn Fn(SpeedProgress)>) -> (SpeedResult, Rc<RefCell<FakeState>>) {
        let (conn, st) = FakeConn::new(dl, ul);
        let cell = RefCell::new(Some(Box::new(conn) as Box<dyn HttpConn>));
        let base = Instant::now();
        let tick = Cell::new(0u64);
        let mut now_fn = || {
            let k = tick.get();
            tick.set(k + 1);
            base + Duration::from_millis(k)
        };
        let res = run_test_with(
            on_prog,
            cancel,
            Duration::from_secs(90),
            &|| Ok(cell.borrow_mut().take().unwrap()),
            &mut now_fn,
        );
        (res, st)
    }

    #[test]
    fn complete_requires_exact_download_and_upload_ack() {
        let cancel = AtomicBool::new(false);
        let updates = RefCell::new(Vec::new());
        let (res, st) = run_fake(
            FakeResp::new(200, MAX_DOWNLOAD_BYTES, &[], None),
            FakeResp::new(200, 0, &[("cf-meta-upload-bytes", &MAX_UPLOAD_BYTES.to_string())], None),
            &cancel,
            Some(&|p| updates.borrow_mut().push(p)),
        );
        assert_eq!(res.status, "complete");
        assert!(!res.partial);
        assert_eq!(res.download_bytes, MAX_DOWNLOAD_BYTES);
        assert_eq!(res.upload_confirmed_bytes, MAX_UPLOAD_BYTES);
        assert_eq!(st.borrow().sent, MAX_UPLOAD_BYTES);
        assert_eq!(res.latency_samples_ms.len(), LATENCY_SAMPLES);
        assert!(res.download_mbps.unwrap() > 0.0);
        assert!(res.upload_mbps.unwrap() > 0.0);
        assert!(st.borrow().closed);
    }

    #[test]
    fn truncated_compressed_and_bad_ack_rejected() {
        let cancel = AtomicBool::new(false);
        let (trunc, st1) = run_fake(
            FakeResp::new(200, MAX_DOWNLOAD_BYTES, &[], Some(123)),
            FakeResp::new(200, 0, &[("cf-meta-upload-bytes", &MAX_UPLOAD_BYTES.to_string())], None),
            &cancel,
            None,
        );
        assert_eq!(trunc.status, "error");
        assert_eq!(trunc.download_bytes, 123);
        assert_eq!(trunc.download_mbps, None);
        assert_eq!(st1.borrow().sent, 0);
        assert!(trunc.partial);

        let (gzip, _) = run_fake(
            FakeResp::new(200, MAX_DOWNLOAD_BYTES, &[("Content-Encoding", "gzip")], None),
            FakeResp::new(200, 0, &[], None),
            &cancel,
            None,
        );
        assert_eq!(gzip.status, "error");
        assert_eq!(gzip.download_bytes, 0);

        let (bad_ack, _) = run_fake(
            FakeResp::new(200, MAX_DOWNLOAD_BYTES, &[], None),
            FakeResp::new(200, 0, &[("cf-meta-upload-bytes", "3")], None),
            &cancel,
            None,
        );
        assert_eq!(bad_ack.status, "error");
        assert!(bad_ack.download_mbps.unwrap() > 0.0);
        assert_eq!(bad_ack.upload_mbps, None);
        assert_eq!(bad_ack.upload_confirmed_bytes, 3);
        assert!(bad_ack.partial);
    }

    #[test]
    fn gio_tls_conn_respects_content_length_framing_and_unexpected_bytes() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];

            // 1. Keep-alive GET with Content-Length: 0 and `colo` header; socket stays open.
            let _ = sock.read(&mut buf).unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\ncolo: NRT\r\n\r\n")
                .unwrap();
            sock.flush().unwrap();

            // 2. Keep-alive GET with Content-Length: 5; socket stays open after body.
            let _ = sock.read(&mut buf).unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
                .unwrap();
            sock.flush().unwrap();

            // 3. Keep-alive GET with Content-Length: 0 but unexpected trailing body bytes.
            let _ = sock.read(&mut buf).unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\nEXTRA")
                .unwrap();
            sock.flush().unwrap();

            // Hold socket open briefly until client closes.
            let _ = sock.read(&mut buf);
        });

        let client = gio::SocketClient::new();
        client.set_tls(false);
        client.set_timeout(1);
        let cancellable = gio::Cancellable::new();
        let stream: gio::IOStream = client
            .connect_to_host("127.0.0.1", port, Some(&cancellable))
            .unwrap()
            .upcast();
        let mut conn = GioTlsConn {
            stream,
            cancellable,
            rx_buf: Vec::with_capacity(8192),
            rx_pos: 0,
            body_remaining: None,
        };

        // 1. Zero-length body must return empty immediately without blocking on keep-alive socket.
        let h1 = conn.send_get("/__down?bytes=0").unwrap();
        assert_eq!(h1.status, 200);
        assert_eq!(extract_colo(&h1).as_deref(), Some("NRT"));
        assert!(conn.read_body(1).unwrap().is_empty());

        // 2. Fixed-length body reads exact 5 bytes then returns empty without blocking.
        let h2 = conn.send_get("/__down?bytes=5").unwrap();
        assert_eq!(h2.status, 200);
        assert_eq!(conn.read_body(64).unwrap(), b"hello");
        assert!(conn.read_body(1).unwrap().is_empty());

        // 3. Unexpected trailing bytes with Content-Length: 0 are still detected.
        let h3 = conn.send_get("/__down?bytes=0").unwrap();
        assert_eq!(h3.status, 200);
        assert_eq!(conn.read_body(1).unwrap(), b"E");

        conn.close();
        server.join().unwrap();
    }

    #[test]
    fn run_test_with_uses_colo_fallback_when_cf_meta_colo_absent() {
        let cancel = AtomicBool::new(false);
        let mut dl = FakeResp::new(200, MAX_DOWNLOAD_BYTES, &[], None);
        dl.headers.remove("cf-meta-colo");
        dl.headers.insert("colo".into(), "NRT".into());
        let mut ul = FakeResp::new(200, 0, &[("cf-meta-upload-bytes", &MAX_UPLOAD_BYTES.to_string())], None);
        ul.headers.remove("cf-meta-colo");

        let (conn, st) = FakeConn::new(dl, ul);
        for resp in st.borrow_mut().responses.iter_mut() {
            resp.headers.remove("cf-meta-colo");
            resp.headers.insert("colo".into(), "NRT".into());
        }
        let cell = RefCell::new(Some(Box::new(conn) as Box<dyn HttpConn>));
        let base = Instant::now();
        let tick = Cell::new(0u64);
        let mut now_fn = || {
            let k = tick.get();
            tick.set(k + 1);
            base + Duration::from_millis(k)
        };
        let res = run_test_with(
            None,
            &cancel,
            Duration::from_secs(90),
            &|| Ok(cell.borrow_mut().take().unwrap()),
            &mut now_fn,
        );
        assert_eq!(res.status, "complete");
        assert_eq!(res.server_colo.as_deref(), Some("NRT"));
    }
}
