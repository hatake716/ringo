//! MPRIS2 D-Bus サービス (`org.mpris.MediaPlayer2.cliamp`)。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc::UnboundedSender;
use url::Url;
use zbus::interface;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str};

use crate::protocol::{db_to_percent, RepeatMode, Track};

#[derive(Clone, Debug)]
pub enum MprisCommand {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Prev,
    SeekUs(i64),
    SetPositionUs(i64),
    OpenUri(String),
    SetVolume(f64),
    SetShuffle(bool),
    SetLoopStatus(RepeatMode),
}

#[derive(Clone, Debug, Default)]
pub struct MprisSharedSnapshot {
    pub playback_status: String,
    pub track: Option<Track>,
    pub position_us: i64,
    pub duration_us: i64,
    pub volume_linear: f64,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub rate: f64,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_seek: bool,
}

impl MprisSharedSnapshot {
    pub fn from_values(
        status: &str,
        track: Option<Track>,
        position_sec: f64,
        duration_sec: f64,
        volume_db: f64,
        shuffle: bool,
        repeat: RepeatMode,
        speed: f64,
        queue_len: usize,
        seekable: bool,
    ) -> Self {
        let playback_status = match status {
            "playing" => "Playing",
            "paused" => "Paused",
            _ => "Stopped",
        }
        .to_string();
        Self {
            playback_status,
            track,
            position_us: (position_sec.max(0.0) * 1_000_000.0) as i64,
            duration_us: (duration_sec.max(0.0) * 1_000_000.0) as i64,
            volume_linear: (db_to_percent(volume_db) as f64) / 100.0,
            shuffle,
            repeat,
            rate: speed,
            can_go_next: queue_len > 0,
            can_go_previous: queue_len > 0,
            can_seek: seekable,
        }
    }
}

struct MediaPlayer2Root;

#[interface(name = "org.mpris.MediaPlayer2")]
impl MediaPlayer2Root {
    async fn raise(&self) {}
    async fn quit(&self) {}

    #[zbus(property)]
    async fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn identity(&self) -> String {
        "cliamp".to_string()
    }

    #[zbus(property)]
    async fn desktop_entry(&self) -> String {
        "org.nixos.Music".to_string()
    }

    #[zbus(property)]
    async fn supported_uri_schemes(&self) -> Vec<String> {
        vec![
            "file".into(),
            "http".into(),
            "https".into(),
            "spotify".into(),
        ]
    }

    #[zbus(property)]
    async fn supported_mime_types(&self) -> Vec<String> {
        vec![
            "audio/mpeg".into(),
            "audio/flac".into(),
            "audio/ogg".into(),
            "audio/mp4".into(),
        ]
    }
}

struct MediaPlayer2Player {
    snap: Arc<Mutex<MprisSharedSnapshot>>,
    tx: UnboundedSender<MprisCommand>,
}

fn media_url(value: &str) -> Option<Url> {
    Url::parse(value)
        .ok()
        .or_else(|| Url::from_file_path(value).ok())
}

fn track_url(track: &Track) -> Option<Url> {
    // Imported playlists can still contain a bridge path. Playback restores
    // its Spotify identity from the same tag before starting the track.
    if !track.path.starts_with("spotify:") {
        if let Some(id) = track
            .meta
            .get("spotify.id")
            .filter(|id| id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Url::parse(&format!("spotify:track:{id}")).ok();
        }
    }
    media_url(&track.path)
}

fn youtube_thumbnail(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    let mut path = url.path_segments()?;
    let id = match host.strip_prefix("www.").unwrap_or(host) {
        "youtu.be" => path.next()?.to_owned(),
        "youtube.com" | "music.youtube.com" | "m.youtube.com" | "youtube-nocookie.com" => {
            match path.next()? {
                "watch" => url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
                "shorts" | "embed" | "live" | "v" => path.next()?.to_owned(),
                _ => return None,
            }
        }
        _ => return None,
    };
    (id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl MediaPlayer2Player {
    async fn next(&self) {
        let _ = self.tx.send(MprisCommand::Next);
    }

    async fn previous(&self) {
        let _ = self.tx.send(MprisCommand::Prev);
    }

    async fn pause(&self) {
        let _ = self.tx.send(MprisCommand::Pause);
    }

    async fn play_pause(&self) {
        let _ = self.tx.send(MprisCommand::PlayPause);
    }

    async fn stop(&self) {
        let _ = self.tx.send(MprisCommand::Stop);
    }

    async fn play(&self) {
        let _ = self.tx.send(MprisCommand::Play);
    }

    async fn seek(&self, offset: i64) {
        let _ = self.tx.send(MprisCommand::SeekUs(offset));
    }

    async fn set_position(&self, _track_id: OwnedObjectPath, position: i64) {
        let _ = self.tx.send(MprisCommand::SetPositionUs(position));
    }

    async fn open_uri(&self, uri: String) {
        let _ = self.tx.send(MprisCommand::OpenUri(uri));
    }

    #[zbus(property)]
    async fn playback_status(&self) -> String {
        let s = self.snap.lock().unwrap().playback_status.clone();
        if s.is_empty() {
            "Stopped".into()
        } else {
            s
        }
    }

    #[zbus(property)]
    async fn loop_status(&self) -> String {
        match self.snap.lock().unwrap().repeat {
            RepeatMode::Off => "None",
            RepeatMode::All => "Playlist",
            RepeatMode::One => "Track",
        }
        .to_string()
    }

    #[zbus(property)]
    async fn set_loop_status(&self, status: String) {
        let mode = match status.trim().to_ascii_lowercase().as_str() {
            "track" => RepeatMode::One,
            "playlist" => RepeatMode::All,
            _ => RepeatMode::Off,
        };
        let _ = self.tx.send(MprisCommand::SetLoopStatus(mode));
    }

    #[zbus(property)]
    async fn rate(&self) -> f64 {
        let r = self.snap.lock().unwrap().rate;
        if r > 0.0 { r } else { 1.0 }
    }

    #[zbus(property)]
    async fn shuffle(&self) -> bool {
        self.snap.lock().unwrap().shuffle
    }

    #[zbus(property)]
    async fn set_shuffle(&self, value: bool) {
        let _ = self.tx.send(MprisCommand::SetShuffle(value));
    }

    #[zbus(property)]
    async fn volume(&self) -> f64 {
        self.snap.lock().unwrap().volume_linear
    }

    #[zbus(property)]
    async fn set_volume(&self, value: f64) {
        let _ = self.tx.send(MprisCommand::SetVolume(value));
    }

    #[zbus(property)]
    async fn position(&self) -> i64 {
        self.snap.lock().unwrap().position_us
    }

    #[zbus(property)]
    async fn minimum_rate(&self) -> f64 {
        0.25
    }

    #[zbus(property)]
    async fn maximum_rate(&self) -> f64 {
        4.0
    }

    #[zbus(property)]
    async fn can_go_next(&self) -> bool {
        self.snap.lock().unwrap().can_go_next
    }

    #[zbus(property)]
    async fn can_go_previous(&self) -> bool {
        self.snap.lock().unwrap().can_go_previous
    }

    #[zbus(property)]
    async fn can_play(&self) -> bool {
        self.snap.lock().unwrap().can_go_next
    }

    #[zbus(property)]
    async fn can_pause(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn can_seek(&self) -> bool {
        self.snap.lock().unwrap().can_seek
    }

    #[zbus(property)]
    async fn can_control(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn metadata(&self) -> HashMap<String, OwnedValue> {
        let snap = self.snap.lock().unwrap().clone();
        let mut map = HashMap::new();
        let track_path = OwnedObjectPath::try_from("/org/mpris/MediaPlayer2/TrackList/Current")
            .unwrap();
        if let Ok(v) = zbus::zvariant::Value::from(track_path).try_to_owned() {
            map.insert("mpris:trackid".to_string(), v);
        }
        if let Some(tr) = snap.track {
            let url = track_url(&tr);
            let art = tr
                .meta
                .get("art")
                .and_then(|art| media_url(art))
                .map(String::from)
                .or_else(|| url.as_ref().and_then(youtube_thumbnail));
            if let Some(url) = url {
                map.insert(
                    "xesam:url".into(),
                    OwnedValue::from(Str::from(url.as_str())),
                );
            }
            if let Some(art) = art {
                map.insert("mpris:artUrl".into(), OwnedValue::from(Str::from(art)));
            }
            let dur = if snap.duration_us > 0 {
                snap.duration_us
            } else {
                tr.duration.max(0) * 1_000_000
            };
            if dur > 0 {
                map.insert("mpris:length".to_string(), OwnedValue::from(dur));
            }
            if !tr.title.is_empty() {
                map.insert(
                    "xesam:title".to_string(),
                    OwnedValue::from(Str::from(tr.title)),
                );
            }
            if !tr.artist.is_empty() {
                if let Ok(v) = zbus::zvariant::Value::from(vec![tr.artist]).try_to_owned() {
                    map.insert("xesam:artist".to_string(), v);
                }
            }
            if !tr.album.is_empty() {
                map.insert(
                    "xesam:album".to_string(),
                    OwnedValue::from(Str::from(tr.album)),
                );
            }
        }
        map
    }
}

pub async fn serve_mpris(
    snap: Arc<Mutex<MprisSharedSnapshot>>,
    tx: UnboundedSender<MprisCommand>,
) -> zbus::Result<zbus::Connection> {
    zbus::connection::Builder::session()?
        .name("org.mpris.MediaPlayer2.cliamp")?
        .serve_at("/org/mpris/MediaPlayer2", MediaPlayer2Root)?
        .serve_at("/org/mpris/MediaPlayer2", MediaPlayer2Player { snap, tx })?
        .build()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn metadata_for(track: Track) -> HashMap<String, OwnedValue> {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let snap = MprisSharedSnapshot {
            track: Some(track),
            ..Default::default()
        };
        MediaPlayer2Player {
            snap: Arc::new(Mutex::new(snap)),
            tx,
        }
        .metadata()
        .await
    }

    #[tokio::test]
    async fn exposes_spotify_identity_for_artwork_lookup() {
        let uri = "spotify:track:4cOdK2wGLETKBW3PvgPWqT";
        let metadata = metadata_for(Track {
            path: uri.into(),
            ..Default::default()
        })
        .await;
        assert_eq!(<&str>::try_from(&metadata["xesam:url"]).unwrap(), uri);
        assert!(!metadata.contains_key("mpris:artUrl"));

        let mut bridge = Track {
            path: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            ..Default::default()
        };
        bridge
            .meta
            .insert("spotify.id".into(), "4cOdK2wGLETKBW3PvgPWqT".into());
        let metadata = metadata_for(bridge).await;
        assert_eq!(<&str>::try_from(&metadata["xesam:url"]).unwrap(), uri);
        assert!(!metadata.contains_key("mpris:artUrl"));
    }

    #[tokio::test]
    async fn uses_youtube_thumbnail_unless_the_track_supplies_art() {
        let mut track = Track {
            path: "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            ..Default::default()
        };
        let metadata = metadata_for(track.clone()).await;
        assert_eq!(
            <&str>::try_from(&metadata["mpris:artUrl"]).unwrap(),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );

        track
            .meta
            .insert("art".into(), "/music/album cover.jpg".into());
        let metadata = metadata_for(track).await;
        assert_eq!(
            <&str>::try_from(&metadata["mpris:artUrl"]).unwrap(),
            "file:///music/album%20cover.jpg"
        );
    }
}
