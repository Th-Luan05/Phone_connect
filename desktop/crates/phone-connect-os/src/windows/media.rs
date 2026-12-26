use async_trait::async_trait;
use phone_connect_core::error::{CoreError, CoreResult};
use phone_connect_core::os::MediaBackend;
use phone_connect_core::proto::{
    MediaActionType, MediaPlayerInfo, MediaStateUpdate, PlaybackStatus, VolumeUpdate,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

#[derive(Debug, Default)]
pub struct WindowsMediaBackend;

impl WindowsMediaBackend {
    pub fn new() -> Self {
        Self
    }

    fn with_endpoint_volume<F, T>(f: F) -> CoreResult<T>
    where
        F: FnOnce(&IAudioEndpointVolume) -> CoreResult<T>,
    {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| CoreError::OsBackend(format!("MMDeviceEnumerator failed: {e}")))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .map_err(|e| CoreError::OsBackend(format!("GetDefaultAudioEndpoint failed: {e}")))?;
            let volume: IAudioEndpointVolume = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| CoreError::OsBackend(format!("IAudioEndpointVolume failed: {e}")))?;
            f(&volume)
        }
    }
}

#[async_trait]
impl MediaBackend for WindowsMediaBackend {
    async fn get_media_state(&self) -> CoreResult<MediaStateUpdate> {
        let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .map_err(|e| CoreError::OsBackend(e.to_string()))?
            .get()
            .map_err(|e| CoreError::OsBackend(e.to_string()))?;

        let current_id = mgr
            .GetCurrentSession()
            .ok()
            .and_then(|s| s.SourceAppUserModelId().ok())
            .map(|h| h.to_string())
            .unwrap_or_default();

        let sessions = mgr
            .GetSessions()
            .map_err(|e| CoreError::OsBackend(e.to_string()))?;

        let mut players = Vec::new();
        for session in sessions {
            let app_id = session
                .SourceAppUserModelId()
                .map(|h| h.to_string())
                .unwrap_or_default();

            let status = session
                .GetPlaybackInfo()
                .ok()
                .and_then(|p| p.PlaybackStatus().ok())
                .map(|st| match st {
                    GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => {
                        PlaybackStatus::Playing
                    }
                    GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => {
                        PlaybackStatus::Paused
                    }
                    GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped => {
                        PlaybackStatus::Stopped
                    }
                    _ => PlaybackStatus::Unspecified,
                })
                .unwrap_or(PlaybackStatus::Unspecified);

            let (title, artist, album) = session
                .TryGetMediaPropertiesAsync()
                .ok()
                .and_then(|op| op.get().ok())
                .map(|props| {
                    (
                        props.Title().map(|h| h.to_string()).unwrap_or_default(),
                        props.Artist().map(|h| h.to_string()).unwrap_or_default(),
                        props.AlbumTitle().map(|h| h.to_string()).unwrap_or_default(),
                    )
                })
                .unwrap_or_default();

            let (duration_ms, position_ms) = session
                .GetTimelineProperties()
                .ok()
                .map(|tl| {
                    let dur = tl.EndTime().map(|t| (t.Duration / 10_000).max(0) as u64).unwrap_or(0);
                    let pos = tl.Position().map(|t| (t.Duration / 10_000).max(0) as u64).unwrap_or(0);
                    (dur, pos)
                })
                .unwrap_or((0, 0));

            players.push(MediaPlayerInfo {
                player_id: app_id.clone(),
                player_name: app_id,
                status: status as i32,
                title,
                artist,
                album,
                duration_ms,
                position_ms,
                can_seek: duration_ms > 0,
                album_art: Vec::new(),
                album_art_hash: String::new(),
            });
        }

        Ok(MediaStateUpdate {
            players,
            active_player_id: current_id,
        })
    }

    async fn send_media_action(&self, player_id: &str, action: MediaActionType) -> CoreResult<()> {
        let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .map_err(|e| CoreError::OsBackend(e.to_string()))?
            .get()
            .map_err(|e| CoreError::OsBackend(e.to_string()))?;

        let target = if player_id.is_empty() {
            mgr.GetCurrentSession().ok()
        } else {
            mgr.GetSessions().ok().and_then(|list| {
                list.into_iter().find(|s| {
                    s.SourceAppUserModelId()
                        .map(|h| h.to_string() == player_id)
                        .unwrap_or(false)
                })
            })
        };

        let Some(session) = target else {
            return Ok(());
        };

        let res = match action {
            MediaActionType::MediaActionPlay => session.TryPlayAsync(),
            MediaActionType::MediaActionPause => session.TryPauseAsync(),
            MediaActionType::MediaActionPlayPause => session.TryTogglePlayPauseAsync(),
            MediaActionType::MediaActionNext => session.TrySkipNextAsync(),
            MediaActionType::MediaActionPrevious => session.TrySkipPreviousAsync(),
            MediaActionType::MediaActionStop => session.TryStopAsync(),
            MediaActionType::MediaActionUnspecified => return Ok(()),
        };
        let _ = res.map_err(|e| CoreError::OsBackend(e.to_string()))?.get();
        Ok(())
    }

    async fn seek(&self, player_id: &str, position_ms: u64) -> CoreResult<()> {
        let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .map_err(|e| CoreError::OsBackend(e.to_string()))?
            .get()
            .map_err(|e| CoreError::OsBackend(e.to_string()))?;

        let target = if player_id.is_empty() {
            mgr.GetCurrentSession().ok()
        } else {
            mgr.GetSessions().ok().and_then(|list| {
                list.into_iter().find(|s| {
                    s.SourceAppUserModelId()
                        .map(|h| h.to_string() == player_id)
                        .unwrap_or(false)
                })
            })
        };

        if let Some(session) = target {
            // Windows TimeSpan ticks = 100 nanoseconds -> ms * 10_000
            let ticks = (position_ms as i64).saturating_mul(10_000);
            let _ = session
                .TryChangePlaybackPositionAsync(ticks)
                .map_err(|e| CoreError::OsBackend(e.to_string()))?
                .get();
        }
        Ok(())
    }

    async fn get_volume(&self) -> CoreResult<VolumeUpdate> {
        Self::with_endpoint_volume(|vol| unsafe {
            let level = vol
                .GetMasterVolumeLevelScalar()
                .map_err(|e| CoreError::OsBackend(e.to_string()))?;
            let muted = vol
                .GetMute()
                .map_err(|e| CoreError::OsBackend(e.to_string()))?
                .as_bool();
            Ok(VolumeUpdate {
                level: level.clamp(0.0, 1.0),
                muted,
            })
        })
    }

    async fn set_volume(
        &self,
        level: Option<f32>,
        muted: Option<bool>,
        delta: Option<f32>,
    ) -> CoreResult<VolumeUpdate> {
        Self::with_endpoint_volume(|vol| unsafe {
            if let Some(target) = level {
                vol.SetMasterVolumeLevelScalar(target.clamp(0.0, 1.0), std::ptr::null())
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
            } else if let Some(d) = delta {
                let current = vol
                    .GetMasterVolumeLevelScalar()
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
                vol.SetMasterVolumeLevelScalar((current + d).clamp(0.0, 1.0), std::ptr::null())
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
            }
            if let Some(m) = muted {
                vol.SetMute(m, std::ptr::null())
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
            }
            let final_level = vol
                .GetMasterVolumeLevelScalar()
                .map_err(|e| CoreError::OsBackend(e.to_string()))?;
            let final_muted = vol
                .GetMute()
                .map_err(|e| CoreError::OsBackend(e.to_string()))?
                .as_bool();
            Ok(VolumeUpdate {
                level: final_level.clamp(0.0, 1.0),
                muted: final_muted,
            })
        })
    }
}
