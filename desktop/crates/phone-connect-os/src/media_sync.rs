use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use phone_connect_core::config::now_ms;
use phone_connect_core::os::MediaBackend;
use phone_connect_core::proto::{envelope, Envelope, MediaStateUpdate, VolumeUpdate};
use tokio::sync::{broadcast, watch};
use tracing::debug;

use crate::subscriptions::SubscriptionState;

/// Watches Desktop MPRIS/SMTC media playback state and system volume **only while**
/// Android explicitly subscribes (`media_live == true`, i.e., foregrounded on Media tab).
/// Parks completely (0% CPU, 0 D-Bus/wpctl calls) whenever not subscribed.
pub fn spawn_media_watcher(
    media: Arc<dyn MediaBackend>,
    subscriptions: Arc<SubscriptionState>,
    outbound_tx: broadcast::Sender<Envelope>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let next_id = AtomicU64::new(70_000);
        let mut last_media: Option<MediaStateUpdate> = None;
        let mut last_volume: Option<VolumeUpdate> = None;

        loop {
            // Park with 0% CPU until Android actually opens the Media tab.
            while !subscriptions.is_media_live() || outbound_tx.receiver_count() == 0 {
                last_media = None;
                last_volume = None;
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return;
                        }
                    }
                    _ = subscriptions.wait_changed() => {}
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                }
            }

            // Immediately fetch and emit current state, then poll every 800ms while active.
            if let Ok(state) = media.get_media_state().await {
                if media_state_changed(last_media.as_ref(), &state) {
                    let outbound_state = strip_unchanged_album_art(last_media.as_ref(), &state);
                    last_media = Some(state);
                    let env = Envelope {
                        id: next_id.fetch_add(1, Ordering::Relaxed),
                        timestamp_ms: now_ms(),
                        payload: Some(envelope::Payload::MediaStateUpdate(outbound_state)),
                    };
                    let _ = outbound_tx.send(env);
                }
            }

            match media.get_volume().await {
                Ok(vol) => {
                    if volume_changed(last_volume.as_ref(), &vol) {
                        last_volume = Some(vol.clone());
                        let env = Envelope {
                            id: next_id.fetch_add(1, Ordering::Relaxed),
                            timestamp_ms: now_ms(),
                            payload: Some(envelope::Payload::VolumeUpdate(vol)),
                        };
                        let _ = outbound_tx.send(env);
                    }
                }
                Err(e) => debug!(error = %e, "media_watcher get_volume failed"),
            }

            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                _ = subscriptions.wait_changed() => {}
                _ = tokio::time::sleep(Duration::from_millis(800)) => {}
            }
        }
    });
}

fn volume_changed(prev: Option<&VolumeUpdate>, curr: &VolumeUpdate) -> bool {
    match prev {
        None => true,
        Some(p) => p.muted != curr.muted || (p.level - curr.level).abs() >= 0.005,
    }
}

fn media_state_changed(prev: Option<&MediaStateUpdate>, curr: &MediaStateUpdate) -> bool {
    let Some(p) = prev else {
        return true;
    };
    if p.active_player_id != curr.active_player_id || p.players.len() != curr.players.len() {
        return true;
    }
    for (a, b) in p.players.iter().zip(curr.players.iter()) {
        if a.player_id != b.player_id
            || a.status != b.status
            || a.title != b.title
            || a.artist != b.artist
            || a.album != b.album
            || a.duration_ms != b.duration_ms
            || a.album_art_hash != b.album_art_hash
            || a.can_seek != b.can_seek
            || a.position_ms.abs_diff(b.position_ms) >= 500
        {
            return true;
        }
    }
    false
}

fn strip_unchanged_album_art(
    prev: Option<&MediaStateUpdate>,
    curr: &MediaStateUpdate,
) -> MediaStateUpdate {
    let Some(p) = prev else {
        return curr.clone();
    };
    let mut out = curr.clone();
    for player in &mut out.players {
        if !player.album_art_hash.is_empty()
            && p.players
                .iter()
                .any(|old| old.player_id == player.player_id && old.album_art_hash == player.album_art_hash)
        {
            player.album_art.clear();
        }
    }
    out
}
