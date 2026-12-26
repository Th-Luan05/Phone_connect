use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use phone_connect_core::config::{now_ms, AppConfig};
use phone_connect_core::error::{CoreError, CoreResult};
use phone_connect_core::file_transfer::sha256_bytes;
use phone_connect_core::os::ClipboardBackend;
use phone_connect_core::proto::{envelope, ClipboardSync, Envelope};
use phone_connect_core::MAX_CLIPBOARD_BYTES;
use tokio::sync::{broadcast, watch, Mutex, RwLock};
use tracing::{debug, warn};

/// Tracks the most recent clipboard SHA-256 hash written/observed by Phone Connect
/// to prevent infinite Echo Loops between Desktop and Android.
#[derive(Debug, Default)]
pub struct ClipboardGuard {
    last_hash: Mutex<Option<String>>,
}

impl ClipboardGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies an incoming `ClipboardSync` from a peer if it passes size validation
    /// and is not an echo of the most recent local clipboard state.
    pub async fn apply_remote(
        &self,
        backend: &dyn ClipboardBackend,
        sync: &ClipboardSync,
    ) -> CoreResult<bool> {
        if sync.text.len() > MAX_CLIPBOARD_BYTES {
            return Err(CoreError::FrameTooLarge {
                size: sync.text.len(),
                max: MAX_CLIPBOARD_BYTES,
            });
        }

        let computed_hash = sha256_bytes(sync.text.as_bytes());
        if !sync.sha256.is_empty() && !sync.sha256.eq_ignore_ascii_case(&computed_hash) {
            warn!("Ignoring ClipboardSync with mismatched SHA-256");
            return Ok(false);
        }

        {
            let mut last = self.last_hash.lock().await;
            if last.as_deref() == Some(computed_hash.as_str()) {
                debug!("Suppressed clipboard echo loop (matching SHA-256)");
                return Ok(false);
            }
            *last = Some(computed_hash);
        }

        backend.set_text(&sync.text).await?;
        Ok(true)
    }

    /// Builds a `ClipboardSync` payload for an explicit manual send from Desktop -> Android,
    /// updating the echo guard so receiving the same text back won't loop.
    pub async fn prepare_manual_send(
        &self,
        local_device_id: &str,
        text: &str,
    ) -> CoreResult<ClipboardSync> {
        if text.is_empty() {
            return Err(CoreError::OsBackend("Clipboard is empty".into()));
        }
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(CoreError::FrameTooLarge {
                size: text.len(),
                max: MAX_CLIPBOARD_BYTES,
            });
        }
        let hash = sha256_bytes(text.as_bytes());
        *self.last_hash.lock().await = Some(hash.clone());
        Ok(ClipboardSync {
            text: text.to_string(),
            sha256: hash,
            origin_device_id: local_device_id.to_string(),
            is_url: is_http_url(text),
        })
    }

    /// Checks whether a locally read clipboard string is new; if so, updates the guard
    /// and returns a `ClipboardSync` message ready to broadcast to connected peers.
    pub async fn check_local_change(
        &self,
        local_device_id: &str,
        text: &str,
    ) -> Option<ClipboardSync> {
        if text.is_empty() || text.len() > MAX_CLIPBOARD_BYTES {
            return None;
        }

        let hash = sha256_bytes(text.as_bytes());
        let mut last = self.last_hash.lock().await;
        if last.as_deref() == Some(hash.as_str()) {
            return None;
        }
        *last = Some(hash.clone());

        Some(ClipboardSync {
            text: text.to_string(),
            sha256: hash,
            origin_device_id: local_device_id.to_string(),
            is_url: is_http_url(text),
        })
    }
}

pub fn is_http_url(text: &str) -> bool {
    let trimmed = text.trim();
    (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && !trimmed.contains(char::is_whitespace)
}

/// Polls the Desktop OS clipboard and broadcasts new plain-text / URL changes
/// to all connected & trusted Android sessions via `outbound_tx`.
pub fn spawn_clipboard_watcher(
    config: Arc<RwLock<AppConfig>>,
    backend: Arc<dyn ClipboardBackend>,
    guard: Arc<ClipboardGuard>,
    outbound_tx: broadcast::Sender<Envelope>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let next_id = AtomicU64::new(50_000);

        // Seed initial clipboard hash so we don't push stale content on startup.
        if let Ok(Some(initial)) = backend.get_text().await {
            let dev_id = config.read().await.device_id.clone();
            let _ = guard.check_local_change(&dev_id, &initial).await;
        }

        let mut interval = tokio::time::interval(Duration::from_millis(750));
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    if outbound_tx.receiver_count() == 0 {
                        continue;
                    }
                    if let Ok(Some(text)) = backend.get_text().await {
                        let dev_id = config.read().await.device_id.clone();
                        if let Some(sync) = guard.check_local_change(&dev_id, &text).await {
                            let env = Envelope {
                                id: next_id.fetch_add(1, Ordering::Relaxed),
                                timestamp_ms: now_ms(),
                                payload: Some(envelope::Payload::ClipboardSync(sync)),
                            };
                            let _ = outbound_tx.send(env);
                        }
                    }
                }
            }
        }
    });
}
