use flate2::read::GzDecoder;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct SessionData {
    pub session_id: String,
    pub file_id: i64,
    pub updated: Option<SystemTime>,
    pub is_networked: bool,
    pub networked_path: Option<PathBuf>,
    pub in_use: bool,
}

pub struct SessionManager {
    blender_files_dir: PathBuf,
    sessions: Mutex<HashMap<String, SessionData>>,
}

impl SessionManager {
    pub fn new(blender_files_dir: PathBuf) -> Self {
        Self {
            blender_files_dir,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn cleanup_all_files(&self) {
        if self.blender_files_dir.exists() {
            let _ = fs::remove_dir_all(&self.blender_files_dir);
        }
    }

    pub fn validate_session_id(session_id: &str) -> Result<(), String> {
        if session_id.is_empty()
            || session_id.contains('/')
            || session_id.contains('\\')
            || session_id.contains('\0')
            || session_id == "."
            || session_id == ".."
            || session_id.contains("..")
        {
            return Err(format!("invalid session id: {session_id:?}"));
        }
        Ok(())
    }

    pub fn blend_file_path(&self, session_id: &str) -> Result<PathBuf, String> {
        Self::validate_session_id(session_id)?;
        Ok(self.blender_files_dir.join(format!("{session_id}.blend")))
    }

    pub fn get_or_create(&self, session_id: &str) -> Result<SessionData, String> {
        Self::validate_session_id(session_id)?;
        let mut guard = self.sessions.lock().unwrap();
        let entry = guard
            .entry(session_id.to_string())
            .or_insert_with(|| SessionData {
                session_id: session_id.to_string(),
                file_id: 0,
                updated: None,
                is_networked: false,
                networked_path: None,
                in_use: false,
            });
        Ok(entry.clone())
    }

    pub fn get(&self, session_id: &str) -> Option<SessionData> {
        self.sessions.lock().unwrap().get(session_id).cloned()
    }

    pub fn set_in_use(&self, session_id: &str, in_use: bool) {
        if let Some(s) = self.sessions.lock().unwrap().get_mut(session_id) {
            s.in_use = in_use;
        }
    }

    pub fn mark_updating(&self, session_id: &str, is_networked: bool) {
        if let Some(s) = self.sessions.lock().unwrap().get_mut(session_id) {
            s.file_id = -1;
            s.is_networked = is_networked;
        }
    }

    pub fn mark_updated(&self, session_id: &str, file_id: i64, networked_path: Option<PathBuf>) {
        if let Some(s) = self.sessions.lock().unwrap().get_mut(session_id) {
            s.file_id = file_id;
            s.updated = Some(SystemTime::now());
            if let Some(p) = networked_path {
                s.is_networked = true;
                s.networked_path = Some(p);
            }
        }
    }

    pub fn get_file_path(&self, session_id: &str) -> Option<PathBuf> {
        let sess = self.get(session_id)?;
        if sess.file_id == 0 || sess.updated.is_none() {
            return None;
        }
        let path = if !sess.is_networked {
            self.blend_file_path(session_id).ok()?
        } else {
            sess.networked_path?
        };
        if path.exists() {
            Some(path)
        } else {
            None
        }
    }

    pub fn delete_session(&self, session_id: &str) {
        self.sessions.lock().unwrap().remove(session_id);
        if let Ok(path) = self.blend_file_path(session_id) {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
        }
    }

    pub fn cleanup_delayed(self: &Arc<Self>, delay_ms: u64, session_ids: Vec<String>) {
        if session_ids.is_empty() {
            return;
        }
        {
            let mut guard = self.sessions.lock().unwrap();
            for id in &session_ids {
                if let Some(s) = guard.get_mut(id) {
                    s.in_use = false;
                }
            }
        }
        let mgr = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            for id in session_ids {
                let should_delete = {
                    let guard = mgr.sessions.lock().unwrap();
                    guard.get(&id).is_some_and(|s| !s.in_use)
                };
                if should_delete {
                    mgr.delete_session(&id);
                }
            }
        });
    }
}

pub fn get_session_network_path(path: &str, session_id: &str) -> Option<PathBuf> {
    let short = session_id.split('-').next().unwrap_or(session_id);
    let p = Path::new(path);
    let parent = p.parent().unwrap_or_else(|| Path::new(""));
    let stem = p.file_stem()?.to_str()?;
    Some(parent.join(format!("{stem}.{short}.blend")))
}

pub enum UploadState {
    Raw {
        writer: BufWriter<File>,
    },
    GZip {
        tmp_gz: PathBuf,
        writer: BufWriter<File>,
        target_path: PathBuf,
    },
}

pub struct FileUpload {
    pub session_id: String,
    pub file_id: i64,
    state: UploadState,
}

impl FileUpload {
    pub fn new(
        target_path: PathBuf,
        session_id: String,
        file_id: i64,
        compression: i32,
    ) -> io::Result<Self> {
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let state = match compression {
            0 => UploadState::Raw {
                writer: BufWriter::new(File::create(&target_path)?),
            },
            1 => {
                let mut tmp_gz = target_path.clone();
                let name = format!(
                    "{}.gz.part",
                    target_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("upload")
                );
                tmp_gz.set_file_name(name);
                let writer = BufWriter::new(File::create(&tmp_gz)?);
                UploadState::GZip {
                    tmp_gz,
                    writer,
                    target_path,
                }
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsupported compression: {other}"),
                ));
            }
        };
        Ok(Self {
            session_id,
            file_id,
            state,
        })
    }

    pub fn write_chunk(&mut self, data: &[u8]) -> io::Result<()> {
        match &mut self.state {
            UploadState::Raw { writer } | UploadState::GZip { writer, .. } => {
                writer.write_all(data)?;
                writer.flush()
            }
        }
    }

    pub fn finalize(self) -> io::Result<()> {
        match self.state {
            UploadState::Raw { mut writer } => writer.flush(),
            UploadState::GZip {
                tmp_gz,
                mut writer,
                target_path,
            } => {
                writer.flush()?;
                drop(writer);
                let gz_file = File::open(&tmp_gz)?;
                let mut decoder = GzDecoder::new(gz_file);
                let mut out = BufWriter::new(File::create(&target_path)?);
                let res = io::copy(&mut decoder, &mut out).and_then(|_| out.flush());
                let _ = fs::remove_file(&tmp_gz);
                res
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    #[test]
    fn gzip_upload_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sess1.blend");
        let payload = b"BLENDER-v420fakeblenddata1234567890";
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(payload).unwrap();
        let gz = enc.finish().unwrap();

        let mut up = FileUpload::new(target.clone(), "sess1".into(), 99, 1).unwrap();
        up.write_chunk(&gz[..10]).unwrap();
        up.write_chunk(&gz[10..]).unwrap();
        up.finalize().unwrap();
        assert_eq!(fs::read(&target).unwrap(), payload);
    }

    #[test]
    fn rejects_traversal_session_id() {
        let mgr = SessionManager::new(PathBuf::from("/tmp/bf"));
        assert!(mgr.blend_file_path("../etc/passwd").is_err());
        assert!(mgr.blend_file_path("a/b").is_err());
    }
}
