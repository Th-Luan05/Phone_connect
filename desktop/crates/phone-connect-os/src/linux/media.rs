use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

use async_trait::async_trait;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use phone_connect_core::error::{CoreError, CoreResult};
use phone_connect_core::os::MediaBackend;
use phone_connect_core::proto::{
    MediaActionType, MediaPlayerInfo, MediaStateUpdate, PlaybackStatus, VolumeUpdate,
};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::sync::Mutex;
use tracing::{debug, warn};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_ROOT_IFACE: &str = "org.mpris.MediaPlayer2";
const MPRIS_PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const MAX_ALBUM_ART_DIM: u32 = 256;

/// Fedora KDE `MediaBackend` using MPRIS over D-Bus (`zbus`) and PipeWire (`wpctl`).
pub struct LinuxMediaBackend {
    conn: Mutex<Option<Connection>>,
    active_player_id: Mutex<Option<String>>,
}

impl Default for LinuxMediaBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxMediaBackend {
    pub fn new() -> Self {
        Self {
            conn: Mutex::new(None),
            active_player_id: Mutex::new(None),
        }
    }

    pub async fn set_active_player(&self, player_id: String) {
        *self.active_player_id.lock().await = Some(player_id);
    }

    async fn session_bus(&self) -> CoreResult<Connection> {
        let mut guard = self.conn.lock().await;
        if let Some(conn) = guard.as_ref() {
            return Ok(conn.clone());
        }
        let conn = Connection::session()
            .await
            .map_err(|e| CoreError::OsBackend(format!("Failed to connect to D-Bus session: {e}")))?;
        *guard = Some(conn.clone());
        Ok(conn)
    }

    async fn list_mpris_bus_names(&self, conn: &Connection) -> CoreResult<Vec<String>> {
        let dbus = Proxy::new(
            conn,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .await
        .map_err(|e| CoreError::OsBackend(format!("D-Bus proxy failed: {e}")))?;

        let names: Vec<String> = dbus
            .call("ListNames", &())
            .await
            .map_err(|e| CoreError::OsBackend(format!("ListNames failed: {e}")))?;

        Ok(names
            .into_iter()
            .filter(|n| n.starts_with(MPRIS_PREFIX))
            .collect())
    }

    async fn inspect_player(&self, conn: &Connection, bus_name: &str) -> Option<MediaPlayerInfo> {
        let root_proxy = Proxy::new(conn, bus_name, MPRIS_PATH, MPRIS_ROOT_IFACE)
            .await
            .ok()?;
        let player_proxy = Proxy::new(conn, bus_name, MPRIS_PATH, MPRIS_PLAYER_IFACE)
            .await
            .ok()?;

        let player_name: String = root_proxy
            .get_property("Identity")
            .await
            .unwrap_or_else(|_| {
                bus_name
                    .strip_prefix(MPRIS_PREFIX)
                    .unwrap_or(bus_name)
                    .to_string()
            });

        let status_str: String = player_proxy
            .get_property("PlaybackStatus")
            .await
            .unwrap_or_else(|_| "Stopped".to_string());
        let status = match status_str.as_str() {
            "Playing" => PlaybackStatus::Playing,
            "Paused" => PlaybackStatus::Paused,
            "Stopped" => PlaybackStatus::Stopped,
            _ => PlaybackStatus::Unspecified,
        };

        let position_us: i64 = player_proxy.get_property("Position").await.unwrap_or(0);
        let can_seek: bool = player_proxy.get_property("CanSeek").await.unwrap_or(false);

        let metadata: HashMap<String, OwnedValue> = player_proxy
            .get_property("Metadata")
            .await
            .unwrap_or_default();

        let title = metadata
            .get("xesam:title")
            .and_then(|v| value_as_string(v))
            .unwrap_or_default();

        let artist = metadata
            .get("xesam:artist")
            .and_then(|v| value_as_string_list(v))
            .unwrap_or_default();

        let album = metadata
            .get("xesam:album")
            .and_then(|v| value_as_string(v))
            .unwrap_or_default();

        let duration_us = metadata
            .get("mpris:length")
            .and_then(|v| value_as_u64(v))
            .unwrap_or(0);

        let (album_art, album_art_hash) = match metadata
            .get("mpris:artUrl")
            .and_then(|v| value_as_string(v))
        {
            Some(url) if url.starts_with("file://") => {
                let path_str = url.trim_start_matches("file://");
                let decoded = percent_decode(path_str);
                match load_and_compress_album_art(Path::new(&decoded)) {
                    Ok((bytes, hash)) => (bytes, hash),
                    Err(e) => {
                        debug!(path = %decoded, error = %e, "Skipping unreadable album art");
                        (Vec::new(), String::new())
                    }
                }
            }
            _ => (Vec::new(), String::new()),
        };

        Some(MediaPlayerInfo {
            player_id: bus_name.to_string(),
            player_name,
            status: status as i32,
            title,
            artist,
            album,
            duration_ms: duration_us / 1000,
            position_ms: position_us.max(0) as u64 / 1000,
            can_seek,
            album_art,
            album_art_hash,
        })
    }
}

#[async_trait]
impl MediaBackend for LinuxMediaBackend {
    async fn get_media_state(&self) -> CoreResult<MediaStateUpdate> {
        let conn = self.session_bus().await?;
        let names = self.list_mpris_bus_names(&conn).await?;

        let mut players = Vec::new();
        for name in names {
            if let Some(info) = self.inspect_player(&conn, &name).await {
                players.push(info);
            }
        }

        let preferred = self.active_player_id.lock().await.clone();
        let active_player_id = preferred
            .filter(|id| players.iter().any(|p| &p.player_id == id))
            .or_else(|| {
                players
                    .iter()
                    .find(|p| p.status == PlaybackStatus::Playing as i32)
                    .map(|p| p.player_id.clone())
            })
            .or_else(|| players.first().map(|p| p.player_id.clone()))
            .unwrap_or_default();

        Ok(MediaStateUpdate {
            players,
            active_player_id,
        })
    }

    async fn send_media_action(&self, player_id: &str, action: MediaActionType) -> CoreResult<()> {
        let conn = self.session_bus().await?;
        let target = if player_id.is_empty() {
            let state = self.get_media_state().await?;
            if state.active_player_id.is_empty() {
                return Ok(());
            }
            state.active_player_id
        } else {
            player_id.to_string()
        };

        let proxy = Proxy::new(&conn, target.as_str(), MPRIS_PATH, MPRIS_PLAYER_IFACE)
            .await
            .map_err(|e| CoreError::OsBackend(format!("MPRIS proxy failed: {e}")))?;

        let method = match action {
            MediaActionType::MediaActionPlay => "Play",
            MediaActionType::MediaActionPause => "Pause",
            MediaActionType::MediaActionPlayPause => "PlayPause",
            MediaActionType::MediaActionNext => "Next",
            MediaActionType::MediaActionPrevious => "Previous",
            MediaActionType::MediaActionStop => "Stop",
            MediaActionType::MediaActionUnspecified => return Ok(()),
        };

        proxy
            .call_noreply(method, &())
            .await
            .map_err(|e| CoreError::OsBackend(format!("MPRIS {method} failed: {e}")))?;
        Ok(())
    }

    async fn seek(&self, player_id: &str, position_ms: u64) -> CoreResult<()> {
        let conn = self.session_bus().await?;
        let target = if player_id.is_empty() {
            let state = self.get_media_state().await?;
            if state.active_player_id.is_empty() {
                return Ok(());
            }
            state.active_player_id
        } else {
            player_id.to_string()
        };

        let proxy = Proxy::new(&conn, target.as_str(), MPRIS_PATH, MPRIS_PLAYER_IFACE)
            .await
            .map_err(|e| CoreError::OsBackend(format!("MPRIS proxy failed: {e}")))?;

        let metadata: HashMap<String, OwnedValue> =
            proxy.get_property("Metadata").await.unwrap_or_default();

        let target_us = (position_ms as i64).saturating_mul(1000);

        if let Some(track_id) = metadata
            .get("mpris:trackid")
            .and_then(|v| value_as_object_path(v))
        {
            proxy
                .call_noreply("SetPosition", &(track_id, target_us))
                .await
                .map_err(|e| CoreError::OsBackend(format!("MPRIS SetPosition failed: {e}")))?;
        } else {
            // Fallback to relative Seek if player didn't publish mpris:trackid
            let current_us: i64 = proxy.get_property("Position").await.unwrap_or(0);
            let delta_us = target_us - current_us;
            proxy
                .call_noreply("Seek", &(delta_us,))
                .await
                .map_err(|e| CoreError::OsBackend(format!("MPRIS Seek failed: {e}")))?;
        }

        Ok(())
    }

    async fn get_volume(&self) -> CoreResult<VolumeUpdate> {
        let output = Command::new("wpctl")
            .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
            .output()
            .await
            .map_err(|e| CoreError::OsBackend(format!("wpctl get-volume failed: {e}")))?;

        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(CoreError::OsBackend(format!("wpctl error: {err}")));
        }

        let text = String::from_utf8_lossy(&output.stdout);
        parse_wpctl_volume(&text)
            .ok_or_else(|| CoreError::OsBackend(format!("Unexpected wpctl output: {text}")))
    }

    async fn set_volume(
        &self,
        level: Option<f32>,
        muted: Option<bool>,
        delta: Option<f32>,
    ) -> CoreResult<VolumeUpdate> {
        if let Some(target_level) = level {
            let clamped = target_level.clamp(0.0, 1.0);
            let status = Command::new("wpctl")
                .args([
                    "set-volume",
                    "-l",
                    "1.0",
                    "@DEFAULT_AUDIO_SINK@",
                    &format!("{clamped:.2}"),
                ])
                .status()
                .await
                .map_err(|e| CoreError::OsBackend(format!("wpctl set-volume failed: {e}")))?;
            if !status.success() {
                warn!("wpctl set-volume exited with non-zero status");
            }
        } else if let Some(d) = delta {
            let sign = if d >= 0.0 { "+" } else { "-" };
            let pct = (d.abs() * 100.0).round() as u32;
            let _ = Command::new("wpctl")
                .args([
                    "set-volume",
                    "-l",
                    "1.0",
                    "@DEFAULT_AUDIO_SINK@",
                    &format!("{pct}%{sign}"),
                ])
                .status()
                .await;
        }

        if let Some(m) = muted {
            let flag = if m { "1" } else { "0" };
            let _ = Command::new("wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SINK@", flag])
                .status()
                .await;
        }

        self.get_volume().await
    }
}

/// Parses `wpctl get-volume @DEFAULT_AUDIO_SINK@` output, e.g.:
/// - `Volume: 0.65`
/// - `Volume: 0.40 [MUTED]`
pub fn parse_wpctl_volume(output: &str) -> Option<VolumeUpdate> {
    let trimmed = output.trim();
    let rest = trimmed.strip_prefix("Volume:")?.trim();
    let mut parts = rest.split_whitespace();
    let level: f32 = parts.next()?.parse().ok()?;
    let muted = rest.contains("[MUTED]");
    Some(VolumeUpdate {
        level: level.clamp(0.0, 1.0),
        muted,
    })
}

/// Loads a local image file, resizes it to fit within 256×256, and encodes as JPEG (quality 75).
pub fn load_and_compress_album_art(path: &Path) -> CoreResult<(Vec<u8>, String)> {
    let img = image::open(path)
        .map_err(|e| CoreError::OsBackend(format!("Failed to decode album art: {e}")))?;
    compress_image_to_jpeg(img)
}

pub fn compress_image_to_jpeg(img: image::DynamicImage) -> CoreResult<(Vec<u8>, String)> {
    let resized = if img.width() > MAX_ALBUM_ART_DIM || img.height() > MAX_ALBUM_ART_DIM {
        img.resize(MAX_ALBUM_ART_DIM, MAX_ALBUM_ART_DIM, FilterType::Triangle)
    } else {
        img
    };

    let rgb = resized.to_rgb8();
    let mut out = Cursor::new(Vec::new());
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 75);
    encoder
        .encode_image(&rgb)
        .map_err(|e| CoreError::OsBackend(format!("JPEG encode failed: {e}")))?;

    let bytes = out.into_inner();
    let hash = hex::encode(Sha256::digest(&bytes));
    Ok((bytes, hash))
}

fn value_as_string(v: &OwnedValue) -> Option<String> {
    match &**v {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

fn value_as_string_list(v: &OwnedValue) -> Option<String> {
    match &**v {
        Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .filter_map(|item| match item {
                    Value::Str(s) => Some(s.to_string()),
                    _ => None,
                })
                .collect();
            if items.is_empty() {
                None
            } else {
                Some(items.join(", "))
            }
        }
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

fn value_as_u64(v: &OwnedValue) -> Option<u64> {
    match &**v {
        Value::U64(n) => Some(*n),
        Value::I64(n) => Some((*n).max(0) as u64),
        Value::U32(n) => Some(*n as u64),
        Value::I32(n) => Some((*n).max(0) as u64),
        _ => None,
    }
}

fn value_as_object_path(v: &OwnedValue) -> Option<ObjectPath<'static>> {
    match &**v {
        Value::ObjectPath(p) => ObjectPath::try_from(p.as_str().to_string()).ok(),
        Value::Str(s) => ObjectPath::try_from(s.as_str().to_string()).ok(),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, RgbImage};

    #[test]
    fn parse_wpctl_volume_handles_normal_and_muted() {
        let v1 = parse_wpctl_volume("Volume: 0.72\n").unwrap();
        assert!((v1.level - 0.72).abs() < 1e-5);
        assert!(!v1.muted);

        let v2 = parse_wpctl_volume("Volume: 0.35 [MUTED]\n").unwrap();
        assert!((v2.level - 0.35).abs() < 1e-5);
        assert!(v2.muted);
    }

    #[test]
    fn compress_album_art_resizes_to_256_max() {
        let big = DynamicImage::ImageRgb8(RgbImage::new(600, 400));
        let (bytes, hash) = compress_image_to_jpeg(big).unwrap();
        assert!(!bytes.is_empty());
        assert_eq!(hash.len(), 64);

        let decoded = image::load_from_memory(&bytes).unwrap();
        assert!(decoded.width() <= 256);
        assert!(decoded.height() <= 256);
    }
}
