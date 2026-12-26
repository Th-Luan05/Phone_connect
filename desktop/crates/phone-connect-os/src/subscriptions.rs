use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;

/// Tracks on-demand live feature subscriptions requested by the connected Android UI
/// so Desktop background watchers consume 0% CPU when those tabs are not open.
#[derive(Debug, Default)]
pub struct SubscriptionState {
    media_live: AtomicBool,
    pc_telemetry_live: AtomicBool,
    notify: Notify,
}

impl SubscriptionState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_from_android(&self, media_live: bool, pc_telemetry_live: bool) {
        self.media_live.store(media_live, Ordering::Relaxed);
        self.pc_telemetry_live
            .store(pc_telemetry_live, Ordering::Relaxed);
        self.notify.notify_waiters();
    }

    pub fn is_media_live(&self) -> bool {
        self.media_live.load(Ordering::Relaxed)
    }

    pub fn is_pc_telemetry_live(&self) -> bool {
        self.pc_telemetry_live.load(Ordering::Relaxed)
    }

    pub async fn wait_changed(&self) {
        self.notify.notified().await;
    }
}
