use std::io::{self, Cursor, Read, Write};

pub const PROTOCOL_VERSION: i32 = 7;
pub const CLIENT_VERSION_MAJOR: i32 = 1;
pub const CLIENT_VERSION_MINOR: i32 = 0;
pub const CLIENT_VERSION_PATCH: i32 = 5;
pub const MAX_HEADER_SIZE: usize = 24;
pub const MAX_PACKET_SIZE: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DotNetDecimal {
    pub lo: u32,
    pub mid: u32,
    pub hi: u32,
    pub flags: u32,
}

impl DotNetDecimal {
    pub fn from_f64(val: f64) -> Self {
        if !val.is_finite() || val == 0.0 {
            return Self::default();
        }
        let neg = val < 0.0;
        let scale: u32 = 6;
        let scaled = (val.abs() * 1_000_000.0).round() as u128;
        Self {
            lo: scaled as u32,
            mid: (scaled >> 32) as u32,
            hi: (scaled >> 64) as u32,
            flags: (scale << 16) | if neg { 0x8000_0000 } else { 0 },
        }
    }

    pub fn to_f64(self) -> f64 {
        let mantissa: u128 =
            (self.lo as u128) | ((self.mid as u128) << 32) | ((self.hi as u128) << 64);
        let scale = ((self.flags >> 16) & 0xff) as i32;
        let val = (mantissa as f64) / 10f64.powi(scale);
        if (self.flags & 0x8000_0000) != 0 {
            -val
        } else {
            val
        }
    }
}

pub struct BinReader<'a> {
    cur: Cursor<&'a [u8]>,
}

impl<'a> BinReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            cur: Cursor::new(data),
        }
    }

    pub fn read_u8(&mut self) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.cur.read_exact(&mut b)?;
        Ok(b[0])
    }

    pub fn read_bool(&mut self) -> io::Result<bool> {
        Ok(self.read_u8()? != 0)
    }

    pub fn read_i32(&mut self) -> io::Result<i32> {
        let mut b = [0u8; 4];
        self.cur.read_exact(&mut b)?;
        Ok(i32::from_le_bytes(b))
    }

    pub fn read_u32(&mut self) -> io::Result<u32> {
        let mut b = [0u8; 4];
        self.cur.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    pub fn read_i64(&mut self) -> io::Result<i64> {
        let mut b = [0u8; 8];
        self.cur.read_exact(&mut b)?;
        Ok(i64::from_le_bytes(b))
    }

    #[allow(dead_code)]
    pub fn read_f64(&mut self) -> io::Result<f64> {
        let mut b = [0u8; 8];
        self.cur.read_exact(&mut b)?;
        Ok(f64::from_le_bytes(b))
    }

    pub fn read_decimal(&mut self) -> io::Result<DotNetDecimal> {
        Ok(DotNetDecimal {
            lo: self.read_u32()?,
            mid: self.read_u32()?,
            hi: self.read_u32()?,
            flags: self.read_u32()?,
        })
    }

    pub fn read_raw_string(&mut self) -> io::Result<String> {
        let len = self.read_i32()?;
        if len < 0 || (len as usize) > MAX_PACKET_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid string length: {len}"),
            ));
        }
        let mut buf = vec![0u8; len as usize];
        self.cur.read_exact(&mut buf)?;
        String::from_utf8(buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid utf8: {e}")))
    }

    pub fn read_opt_string(&mut self) -> io::Result<Option<String>> {
        let tag = self.read_u8()?;
        if tag == 0 {
            Ok(None)
        } else {
            Ok(Some(self.read_raw_string()?))
        }
    }

    pub fn read_byte_array(&mut self) -> io::Result<Vec<u8>> {
        let len = self.read_i32()?;
        if len < 0 || (len as usize) > MAX_PACKET_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid byte array length: {len}"),
            ));
        }
        let mut buf = vec![0u8; len as usize];
        self.cur.read_exact(&mut buf)?;
        Ok(buf)
    }

    pub fn read_string_list(&mut self) -> io::Result<Vec<String>> {
        let count = self.read_i32()?;
        if count < 0 || count > 1_000_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid list count: {count}"),
            ));
        }
        let mut out = Vec::with_capacity(count as usize);
        for _ in 0..count {
            out.push(self.read_raw_string()?);
        }
        Ok(out)
    }
}

pub struct BinWriter {
    pub buf: Vec<u8>,
}

impl BinWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[allow(dead_code)]
    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[allow(dead_code)]
    pub fn write_i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[allow(dead_code)]
    pub fn write_decimal(&mut self, d: DotNetDecimal) {
        self.write_u32(d.lo);
        self.write_u32(d.mid);
        self.write_u32(d.hi);
        self.write_u32(d.flags);
    }

    pub fn write_raw_string(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.write_i32(bytes.len() as i32);
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_opt_string(&mut self, s: Option<&str>) {
        match s {
            None => self.write_u8(0),
            Some(v) => {
                self.write_u8(1);
                self.write_raw_string(v);
            }
        }
    }

    pub fn write_byte_array(&mut self, data: &[u8]) {
        self.write_i32(data.len() as i32);
        self.buf.extend_from_slice(data);
    }

    pub fn write_string_list(&mut self, list: &[String]) {
        self.write_i32(list.len() as i32);
        for item in list {
            self.write_raw_string(item);
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderPacketModel {
    pub camera: Option<String>,
    pub cores: i32,
    pub crop: bool,
    pub denoiser: Option<String>,
    pub engine: i32,
    pub fps: i32,
    pub frame: i32,
    pub height: i32,
    pub render_format: Option<String>,
    pub render_type: i32,
    pub samples: i32,
    pub scene: Option<String>,
    pub task_id: Option<String>,
    pub tile_height: i32,
    pub tile_width: i32,
    pub width: i32,
    pub workaround: bool,
    pub x: DotNetDecimal,
    pub x2: DotNetDecimal,
    pub y: DotNetDecimal,
    pub y2: DotNetDecimal,
}

impl Default for RenderPacketModel {
    fn default() -> Self {
        Self {
            camera: Some(String::new()),
            cores: -1,
            crop: false,
            denoiser: Some(String::new()),
            engine: 0,
            fps: 0,
            frame: 0,
            height: 1080,
            render_format: Some(String::new()),
            render_type: 0,
            samples: 128,
            scene: Some(String::new()),
            task_id: None,
            tile_height: -1,
            tile_width: -1,
            width: 1920,
            workaround: false,
            x: DotNetDecimal::from_f64(0.0),
            x2: DotNetDecimal::from_f64(1.0),
            y: DotNetDecimal::from_f64(0.0),
            y2: DotNetDecimal::from_f64(1.0),
        }
    }
}

impl RenderPacketModel {
    pub fn deserialize(r: &mut BinReader<'_>) -> io::Result<Self> {
        Ok(Self {
            camera: r.read_opt_string()?,
            cores: r.read_i32()?,
            crop: r.read_bool()?,
            denoiser: r.read_opt_string()?,
            engine: r.read_i32()?,
            fps: r.read_i32()?,
            frame: r.read_i32()?,
            height: r.read_i32()?,
            render_format: r.read_opt_string()?,
            render_type: r.read_i32()?,
            samples: r.read_i32()?,
            scene: r.read_opt_string()?,
            task_id: r.read_opt_string()?,
            tile_height: r.read_i32()?,
            tile_width: r.read_i32()?,
            width: r.read_i32()?,
            workaround: r.read_bool()?,
            x: r.read_decimal()?,
            x2: r.read_decimal()?,
            y: r.read_decimal()?,
            y2: r.read_decimal()?,
        })
    }

    #[allow(dead_code)]
    pub fn serialize(&self, w: &mut BinWriter) {
        w.write_opt_string(self.camera.as_deref());
        w.write_i32(self.cores);
        w.write_bool(self.crop);
        w.write_opt_string(self.denoiser.as_deref());
        w.write_i32(self.engine);
        w.write_i32(self.fps);
        w.write_i32(self.frame);
        w.write_i32(self.height);
        w.write_opt_string(self.render_format.as_deref());
        w.write_i32(self.render_type);
        w.write_i32(self.samples);
        w.write_opt_string(self.scene.as_deref());
        w.write_opt_string(self.task_id.as_deref());
        w.write_i32(self.tile_height);
        w.write_i32(self.tile_width);
        w.write_i32(self.width);
        w.write_bool(self.workaround);
        w.write_decimal(self.x);
        w.write_decimal(self.x2);
        w.write_decimal(self.y);
        w.write_decimal(self.y2);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InboundPacket {
    CheckProtocol {
        client_version_major: i32,
        client_version_minor: i32,
        client_version_patch: i32,
        protocol_version: i32,
        request_id: Option<String>,
        response_id: Option<String>,
    },
    Auth {
        pass: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
    },
    ComputerInfo {
        request_id: Option<String>,
        response_id: Option<String>,
    },
    IsVersionAvailable {
        request_id: Option<String>,
        response_id: Option<String>,
        version: Option<String>,
    },
    ConsoleActivityRequest {
        request_id: Option<String>,
        response_id: Option<String>,
    },
    CheckSync {
        file_id: i64,
        request_id: Option<String>,
        response_id: Option<String>,
        session_id: Option<String>,
    },
    Recover {
        request_id: Option<String>,
        response_id: Option<String>,
        session_ids: Vec<String>,
    },
    SyncNetwork {
        file_id: i64,
        linux_path: Option<String>,
        macos_path: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        session_id: Option<String>,
        windows_path: Option<String>,
    },
    Sync {
        compression: i32,
        file_id: i64,
        request_id: Option<String>,
        response_id: Option<String>,
        session_id: Option<String>,
    },
    SyncUpload {
        data: Vec<u8>,
        hash: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        upload_id: Option<String>,
    },
    SyncComplete {
        request_id: Option<String>,
        response_id: Option<String>,
        upload_id: Option<String>,
    },
    IsBusy {
        request_id: Option<String>,
        response_id: Option<String>,
    },
    Prepare {
        request_id: Option<String>,
        response_id: Option<String>,
        version: Option<String>,
    },
    Peek {
        file_id: i64,
        request_id: Option<String>,
        response_id: Option<String>,
        session_id: Option<String>,
        version: Option<String>,
    },
    RenderBatch {
        file_id: i64,
        request_id: Option<String>,
        response_id: Option<String>,
        session_id: Option<String>,
        settings: Vec<RenderPacketModel>,
        task_id: Option<String>,
        version: Option<String>,
    },
    Render {
        file_id: i64,
        request_id: Option<String>,
        response_id: Option<String>,
        session_id: Option<String>,
        settings: Option<RenderPacketModel>,
        task_id: Option<String>,
        version: Option<String>,
    },
    CancelRender {
        request_id: Option<String>,
        response_id: Option<String>,
        session: Option<String>,
    },
    Unknown {
        header: String,
    },
}

impl InboundPacket {
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::CheckProtocol { request_id, .. }
            | Self::Auth { request_id, .. }
            | Self::ComputerInfo { request_id, .. }
            | Self::IsVersionAvailable { request_id, .. }
            | Self::ConsoleActivityRequest { request_id, .. }
            | Self::CheckSync { request_id, .. }
            | Self::Recover { request_id, .. }
            | Self::SyncNetwork { request_id, .. }
            | Self::Sync { request_id, .. }
            | Self::SyncUpload { request_id, .. }
            | Self::SyncComplete { request_id, .. }
            | Self::IsBusy { request_id, .. }
            | Self::Prepare { request_id, .. }
            | Self::Peek { request_id, .. }
            | Self::RenderBatch { request_id, .. }
            | Self::Render { request_id, .. }
            | Self::CancelRender { request_id, .. } => request_id.as_deref(),
            Self::Unknown { .. } => None,
        }
    }

    pub fn decode(header: &str, body: &[u8]) -> io::Result<Self> {
        let mut r = BinReader::new(body);
        Ok(match header {
            "checkProtocol" => Self::CheckProtocol {
                client_version_major: r.read_i32()?,
                client_version_minor: r.read_i32()?,
                client_version_patch: r.read_i32()?,
                protocol_version: r.read_i32()?,
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
            },
            "auth" => Self::Auth {
                pass: r.read_opt_string()?,
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
            },
            "computerInfo" => Self::ComputerInfo {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
            },
            "isVersionAvailable" => Self::IsVersionAvailable {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                version: r.read_opt_string()?,
            },
            "consoleActivityRequest" => Self::ConsoleActivityRequest {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
            },
            "checkSync" => Self::CheckSync {
                file_id: r.read_i64()?,
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                session_id: r.read_opt_string()?,
            },
            "recover" => Self::Recover {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                session_ids: r.read_string_list()?,
            },
            "syncNetwork" => Self::SyncNetwork {
                file_id: r.read_i64()?,
                linux_path: r.read_opt_string()?,
                macos_path: r.read_opt_string()?,
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                session_id: r.read_opt_string()?,
                windows_path: r.read_opt_string()?,
            },
            "sync" => Self::Sync {
                compression: r.read_i32()?,
                file_id: r.read_i64()?,
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                session_id: r.read_opt_string()?,
            },
            "syncUpload" => Self::SyncUpload {
                data: r.read_byte_array()?,
                hash: r.read_opt_string()?,
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                upload_id: r.read_opt_string()?,
            },
            "syncComplete" => Self::SyncComplete {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                upload_id: r.read_opt_string()?,
            },
            "isBusy" => Self::IsBusy {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
            },
            "prepare" => Self::Prepare {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                version: r.read_opt_string()?,
            },
            "peek" => Self::Peek {
                file_id: r.read_i64()?,
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                session_id: r.read_opt_string()?,
                version: r.read_opt_string()?,
            },
            "renderBatch" => {
                let file_id = r.read_i64()?;
                let request_id = r.read_opt_string()?;
                let response_id = r.read_opt_string()?;
                let session_id = r.read_opt_string()?;
                let count = r.read_i32()?;
                if count < 0 || count > 100_000 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid renderBatch settings count: {count}"),
                    ));
                }
                let mut settings = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    settings.push(RenderPacketModel::deserialize(&mut r)?);
                }
                let task_id = r.read_opt_string()?;
                let version = r.read_opt_string()?;
                Self::RenderBatch {
                    file_id,
                    request_id,
                    response_id,
                    session_id,
                    settings,
                    task_id,
                    version,
                }
            }
            "render" => {
                let file_id = r.read_i64()?;
                let request_id = r.read_opt_string()?;
                let response_id = r.read_opt_string()?;
                let session_id = r.read_opt_string()?;
                let tag = r.read_u8()?;
                let settings = if tag == 0 {
                    None
                } else {
                    Some(RenderPacketModel::deserialize(&mut r)?)
                };
                let task_id = r.read_opt_string()?;
                let version = r.read_opt_string()?;
                Self::Render {
                    file_id,
                    request_id,
                    response_id,
                    session_id,
                    settings,
                    task_id,
                    version,
                }
            }
            "cancelRender" => Self::CancelRender {
                request_id: r.read_opt_string()?,
                response_id: r.read_opt_string()?,
                session: r.read_opt_string()?,
            },
            _ => Self::Unknown {
                header: header.to_string(),
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OutboundPacket {
    Disconnected {
        is_error: bool,
        reason: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
    },
    #[allow(dead_code)]
    Activity {
        activity: Option<String>,
        progress: f64,
        request_id: Option<String>,
        response_id: Option<String>,
        kind: Option<String>,
    },
    CheckProtocolResp {
        client_version_major: i32,
        client_version_minor: i32,
        client_version_patch: i32,
        protocol_version: i32,
        request_id: Option<String>,
        require_auth: bool,
        response_id: Option<String>,
    },
    AuthResponse {
        is_authenticated: bool,
        request_id: Option<String>,
        response_id: Option<String>,
    },
    ComputerInfoResp {
        cores: i32,
        cuda: bool,
        gpu: bool,
        name: Option<String>,
        os: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
    },
    IsVersionAvailableResp {
        request_id: Option<String>,
        response_id: Option<String>,
        success: bool,
    },
    ConsoleActivityResponse {
        output: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
    },
    CheckSyncResp {
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        success: bool,
    },
    RecoverResp {
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        session_ids: Vec<String>,
        success: bool,
    },
    SyncResp {
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        same_file: bool,
        success: bool,
        upload_id: Option<String>,
    },
    SyncUploadResp {
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        success: bool,
    },
    SyncCompleteResp {
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        success: bool,
    },
    IsBusyResp {
        is_busy: bool,
        request_id: Option<String>,
        response_id: Option<String>,
    },
    PrepareResp {
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        success: bool,
    },
    PeekResp {
        cameras: Vec<String>,
        frame_end: i32,
        frame_start: i32,
        message: Option<String>,
        render_height: i32,
        render_width: i32,
        request_id: Option<String>,
        response_id: Option<String>,
        samples: i32,
        scenes: Vec<String>,
        selected_camera: Option<String>,
        selected_scene: Option<String>,
        success: bool,
    },
    RenderInfoResp {
        request_id: Option<String>,
        response_id: Option<String>,
        task_id: Option<String>,
        tiles_finished: i32,
        tiles_total: i32,
        time: i32,
        time_remaining: i32,
    },
    RenderBatchResult {
        data: Vec<u8>,
        request_id: Option<String>,
        response_id: Option<String>,
        success: bool,
        task_id: Option<String>,
    },
    RenderBatchResp {
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        sub_task_ids: Vec<String>,
        success: bool,
        task_id: Option<String>,
    },
    RenderResp {
        data: Vec<u8>,
        message: Option<String>,
        request_id: Option<String>,
        response_id: Option<String>,
        success: bool,
        task_id: Option<String>,
    },
}

impl OutboundPacket {
    pub fn header(&self) -> &'static str {
        match self {
            Self::Disconnected { .. } => "disconnected",
            Self::Activity { .. } => "activity",
            Self::CheckProtocolResp { .. } => "checkProtocolResp",
            Self::AuthResponse { .. } => "authResponse",
            Self::ComputerInfoResp { .. } => "computerInfoResp",
            Self::IsVersionAvailableResp { .. } => "isVersionAvailableResp",
            Self::ConsoleActivityResponse { .. } => "consoleActivityResponse",
            Self::CheckSyncResp { .. } => "checkSyncResp",
            Self::RecoverResp { .. } => "recoverResp",
            Self::SyncResp { .. } => "syncResp",
            Self::SyncUploadResp { .. } => "syncUploadResp",
            Self::SyncCompleteResp { .. } => "syncCompleteResp",
            Self::IsBusyResp { .. } => "isBusyResp",
            Self::PrepareResp { .. } => "prepareResp",
            Self::PeekResp { .. } => "peekResp",
            Self::RenderInfoResp { .. } => "renderInfoResp",
            Self::RenderBatchResult { .. } => "renderBatchResult",
            Self::RenderBatchResp { .. } => "renderBatchResp",
            Self::RenderResp { .. } => "renderResp",
        }
    }

    pub fn set_response_id(&mut self, id: Option<&str>) {
        let owned = id.map(ToString::to_string);
        match self {
            Self::Disconnected { response_id, .. }
            | Self::Activity { response_id, .. }
            | Self::CheckProtocolResp { response_id, .. }
            | Self::AuthResponse { response_id, .. }
            | Self::ComputerInfoResp { response_id, .. }
            | Self::IsVersionAvailableResp { response_id, .. }
            | Self::ConsoleActivityResponse { response_id, .. }
            | Self::CheckSyncResp { response_id, .. }
            | Self::RecoverResp { response_id, .. }
            | Self::SyncResp { response_id, .. }
            | Self::SyncUploadResp { response_id, .. }
            | Self::SyncCompleteResp { response_id, .. }
            | Self::IsBusyResp { response_id, .. }
            | Self::PrepareResp { response_id, .. }
            | Self::PeekResp { response_id, .. }
            | Self::RenderInfoResp { response_id, .. }
            | Self::RenderBatchResult { response_id, .. }
            | Self::RenderBatchResp { response_id, .. }
            | Self::RenderResp { response_id, .. } => *response_id = owned,
        }
    }

    pub fn encode_body(&self) -> Vec<u8> {
        let mut w = BinWriter::new();
        match self {
            Self::Disconnected {
                is_error,
                reason,
                request_id,
                response_id,
            } => {
                w.write_bool(*is_error);
                w.write_opt_string(reason.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
            }
            Self::Activity {
                activity,
                progress,
                request_id,
                response_id,
                kind,
            } => {
                w.write_opt_string(activity.as_deref());
                w.write_f64(*progress);
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_opt_string(kind.as_deref());
            }
            Self::CheckProtocolResp {
                client_version_major,
                client_version_minor,
                client_version_patch,
                protocol_version,
                request_id,
                require_auth,
                response_id,
            } => {
                w.write_i32(*client_version_major);
                w.write_i32(*client_version_minor);
                w.write_i32(*client_version_patch);
                w.write_i32(*protocol_version);
                w.write_opt_string(request_id.as_deref());
                w.write_bool(*require_auth);
                w.write_opt_string(response_id.as_deref());
            }
            Self::AuthResponse {
                is_authenticated,
                request_id,
                response_id,
            } => {
                w.write_bool(*is_authenticated);
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
            }
            Self::ComputerInfoResp {
                cores,
                cuda,
                gpu,
                name,
                os,
                request_id,
                response_id,
            } => {
                w.write_i32(*cores);
                w.write_bool(*cuda);
                w.write_bool(*gpu);
                w.write_opt_string(name.as_deref());
                w.write_opt_string(os.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
            }
            Self::IsVersionAvailableResp {
                request_id,
                response_id,
                success,
            } => {
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*success);
            }
            Self::ConsoleActivityResponse {
                output,
                request_id,
                response_id,
            } => {
                w.write_opt_string(output.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
            }
            Self::CheckSyncResp {
                message,
                request_id,
                response_id,
                success,
            } => {
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*success);
            }
            Self::RecoverResp {
                message,
                request_id,
                response_id,
                session_ids,
                success,
            } => {
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_string_list(session_ids);
                w.write_bool(*success);
            }
            Self::SyncResp {
                message,
                request_id,
                response_id,
                same_file,
                success,
                upload_id,
            } => {
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*same_file);
                w.write_bool(*success);
                w.write_opt_string(upload_id.as_deref());
            }
            Self::SyncUploadResp {
                message,
                request_id,
                response_id,
                success,
            } => {
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*success);
            }
            Self::SyncCompleteResp {
                message,
                request_id,
                response_id,
                success,
            } => {
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*success);
            }
            Self::IsBusyResp {
                is_busy,
                request_id,
                response_id,
            } => {
                w.write_bool(*is_busy);
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
            }
            Self::PrepareResp {
                message,
                request_id,
                response_id,
                success,
            } => {
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*success);
            }
            Self::PeekResp {
                cameras,
                frame_end,
                frame_start,
                message,
                render_height,
                render_width,
                request_id,
                response_id,
                samples,
                scenes,
                selected_camera,
                selected_scene,
                success,
            } => {
                w.write_string_list(cameras);
                w.write_i32(*frame_end);
                w.write_i32(*frame_start);
                w.write_opt_string(message.as_deref());
                w.write_i32(*render_height);
                w.write_i32(*render_width);
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_i32(*samples);
                w.write_string_list(scenes);
                w.write_opt_string(selected_camera.as_deref());
                w.write_opt_string(selected_scene.as_deref());
                w.write_bool(*success);
            }
            Self::RenderInfoResp {
                request_id,
                response_id,
                task_id,
                tiles_finished,
                tiles_total,
                time,
                time_remaining,
            } => {
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_opt_string(task_id.as_deref());
                w.write_i32(*tiles_finished);
                w.write_i32(*tiles_total);
                w.write_i32(*time);
                w.write_i32(*time_remaining);
            }
            Self::RenderBatchResult {
                data,
                request_id,
                response_id,
                success,
                task_id,
            } => {
                w.write_byte_array(data);
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*success);
                w.write_opt_string(task_id.as_deref());
            }
            Self::RenderBatchResp {
                message,
                request_id,
                response_id,
                sub_task_ids,
                success,
                task_id,
            } => {
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_string_list(sub_task_ids);
                w.write_bool(*success);
                w.write_opt_string(task_id.as_deref());
            }
            Self::RenderResp {
                data,
                message,
                request_id,
                response_id,
                success,
                task_id,
            } => {
                w.write_byte_array(data);
                w.write_opt_string(message.as_deref());
                w.write_opt_string(request_id.as_deref());
                w.write_opt_string(response_id.as_deref());
                w.write_bool(*success);
                w.write_opt_string(task_id.as_deref());
            }
        }
        w.buf
    }

    pub fn write_frame<W: Write>(&self, w: &mut W) -> io::Result<()> {
        let hdr = self.header();
        let bytes = hdr.as_bytes();
        if bytes.len() > MAX_HEADER_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "header exceeds 24 bytes",
            ));
        }
        let mut padded = [b'_'; MAX_HEADER_SIZE];
        padded[..bytes.len()].copy_from_slice(bytes);
        let body = self.encode_body();
        w.write_all(&padded)?;
        w.write_all(&(body.len() as i32).to_le_bytes())?;
        w.write_all(&body)?;
        w.flush()
    }
}

pub fn read_frame<R: Read>(r: &mut R) -> io::Result<(String, Vec<u8>)> {
    let mut hdr_buf = [0u8; MAX_HEADER_SIZE];
    r.read_exact(&mut hdr_buf)?;
    let hdr_str = std::str::from_utf8(&hdr_buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad header utf8: {e}")))?
        .trim_matches('_')
        .to_string();
    let mut sz_buf = [0u8; 4];
    r.read_exact(&mut sz_buf)?;
    let size = i32::from_le_bytes(sz_buf);
    if size < 0 || (size as usize) > MAX_PACKET_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid packet size {size} for {hdr_str}"),
        ));
    }
    let mut body = vec![0u8; size as usize];
    r.read_exact(&mut body)?;
    Ok((hdr_str, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_protocol_resp_matches_dotnet_wire() {
        let pkt = OutboundPacket::CheckProtocolResp {
            client_version_major: 1,
            client_version_minor: 0,
            client_version_patch: 5,
            protocol_version: 7,
            request_id: None,
            require_auth: false,
            response_id: Some("r1".into()),
        };
        let expected = b"\x01\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00\x07\x00\x00\x00\x00\x00\x01\x02\x00\x00\x00r1";
        assert_eq!(pkt.encode_body(), expected);
    }

    #[test]
    fn computer_info_resp_matches_dotnet_wire() {
        let pkt = OutboundPacket::ComputerInfoResp {
            cores: 16,
            cuda: false,
            gpu: false,
            name: Some("nixos".into()),
            os: Some("linux64".into()),
            request_id: None,
            response_id: Some("r2".into()),
        };
        let expected = hex_to_bytes("10000000000001050000006e69786f7301070000006c696e757836340001020000007232");
        assert_eq!(pkt.encode_body(), expected);
    }

    #[test]
    fn is_version_available_resp_matches_dotnet_wire() {
        let pkt = OutboundPacket::IsVersionAvailableResp {
            request_id: None,
            response_id: Some("r3".into()),
            success: true,
        };
        assert_eq!(pkt.encode_body(), b"\x00\x01\x02\x00\x00\x00r3\x01");
    }

    #[test]
    fn decimal_roundtrip() {
        for v in [0.0, 1.0, 0.25, 0.75, -0.5, 0.333333] {
            let d = DotNetDecimal::from_f64(v);
            let back = d.to_f64();
            assert!((v - back).abs() < 1e-6, "{v} vs {back}");
        }
    }

    #[test]
    fn render_packet_roundtrip() {
        let mut w = BinWriter::new();
        w.write_i64(42);
        w.write_opt_string(Some("req-1"));
        w.write_opt_string(None);
        w.write_opt_string(Some("sess-1"));
        w.write_u8(1);
        let model = RenderPacketModel {
            camera: Some("Camera".into()),
            cores: 8,
            crop: true,
            denoiser: Some("OPENIMAGEDENOISE".into()),
            engine: 0,
            fps: 24,
            frame: 10,
            height: 720,
            render_format: Some("PNG".into()),
            render_type: 5,
            samples: 64,
            scene: Some("Scene".into()),
            task_id: Some("t1".into()),
            tile_height: 64,
            tile_width: 64,
            width: 1280,
            workaround: true,
            x: DotNetDecimal::from_f64(0.1),
            x2: DotNetDecimal::from_f64(0.9),
            y: DotNetDecimal::from_f64(0.2),
            y2: DotNetDecimal::from_f64(0.8),
        };
        model.serialize(&mut w);
        w.write_opt_string(Some("task-1"));
        w.write_opt_string(Some("nix-blender"));

        let decoded = InboundPacket::decode("render", &w.buf).unwrap();
        match decoded {
            InboundPacket::Render {
                file_id,
                request_id,
                session_id,
                settings: Some(s),
                task_id,
                version,
                ..
            } => {
                assert_eq!(file_id, 42);
                assert_eq!(request_id.as_deref(), Some("req-1"));
                assert_eq!(session_id.as_deref(), Some("sess-1"));
                assert_eq!(task_id.as_deref(), Some("task-1"));
                assert_eq!(version.as_deref(), Some("nix-blender"));
                assert_eq!(s.cores, 8);
                assert!((s.x.to_f64() - 0.1).abs() < 1e-6);
                assert!((s.y2.to_f64() - 0.8).abs() < 1e-6);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    fn hex_to_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
