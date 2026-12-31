pub mod clipboard_sync;
pub mod command;
pub mod handler;
pub mod media_sync;
pub mod notifications;
pub mod subscriptions;
pub mod telemetry;
pub mod vfs;
pub mod vfs_cache;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "windows")]
pub mod windows;

use std::sync::Arc;

use phone_connect_core::config::{AppConfig, ConfigStore};
use phone_connect_core::os::{ClipboardBackend, CommandBackend, InputBackend, MediaBackend};
use tokio::sync::RwLock;

/// Creates the platform-appropriate OS backends for the current host OS.
pub fn create_platform_backends(
    config: Arc<RwLock<AppConfig>>,
    store: ConfigStore,
) -> (
    Arc<dyn InputBackend>,
    Arc<dyn ClipboardBackend>,
    Arc<dyn MediaBackend>,
    Arc<dyn CommandBackend>,
) {
    let command: Arc<dyn CommandBackend> = Arc::new(command::SubprocessCommandBackend);

    #[cfg(target_os = "linux")]
    {
        let input: Arc<dyn InputBackend> =
            Arc::new(linux::input::WaylandPortalInputBackend::new(config, store));
        let clipboard: Arc<dyn ClipboardBackend> =
            Arc::new(linux::clipboard::LinuxClipboardBackend::new());
        let media: Arc<dyn MediaBackend> = Arc::new(linux::media::LinuxMediaBackend::new());
        (input, clipboard, media, command)
    }

    #[cfg(target_os = "windows")]
    {
        let _ = (config, store);
        let input: Arc<dyn InputBackend> = Arc::new(windows::input::WindowsInputBackend::new());
        let clipboard: Arc<dyn ClipboardBackend> =
            Arc::new(windows::clipboard::WindowsClipboardBackend::new());
        let media: Arc<dyn MediaBackend> = Arc::new(windows::media::WindowsMediaBackend::new());
        (input, clipboard, media, command)
    }
}
