use async_trait::async_trait;

use crate::error::CoreResult;
use crate::proto::{
    MediaActionType, MediaStateUpdate, MouseButton, MouseButtonAction, PresentationCommand,
    VolumeUpdate,
};

/// OS-specific input injection (mouse & presentation shortcuts).
/// - Fedora KDE Wayland: `xdg-desktop-portal` (`RemoteDesktop` + `restore_token`)
/// - Windows 11: Win32 `SendInput`
#[async_trait]
pub trait InputBackend: Send + Sync {
    async fn move_mouse(&self, dx: f32, dy: f32) -> CoreResult<()>;
    async fn mouse_button(&self, button: MouseButton, action: MouseButtonAction) -> CoreResult<()>;
    async fn scroll(&self, dx: f32, dy: f32) -> CoreResult<()>;
    async fn presentation_command(&self, cmd: PresentationCommand) -> CoreResult<()>;

    /// Releases any active OS remote-input session (e.g. closes the Wayland
    /// `xdg-desktop-portal` RemoteDesktop session so the KDE "Remote Control"
    /// indicator disappears immediately when not in use).
    async fn release_session(&self) -> CoreResult<()> {
        Ok(())
    }

    /// Releases the active session if no input events occurred within `max_idle`.
    async fn release_if_idle(&self, _max_idle: std::time::Duration) -> CoreResult<()> {
        Ok(())
    }
}

/// OS-specific plain-text clipboard access.
/// - Fedora KDE Wayland: Klipper D-Bus
/// - Windows 11: Win32 Clipboard API
#[async_trait]
pub trait ClipboardBackend: Send + Sync {
    async fn get_text(&self) -> CoreResult<Option<String>>;
    async fn set_text(&self, text: &str) -> CoreResult<()>;
}

/// OS-specific media playback & system volume control.
/// - Fedora KDE: MPRIS (D-Bus) + PipeWire (`wpctl`)
/// - Windows 11: Windows SMTC + Core Audio API
#[async_trait]
pub trait MediaBackend: Send + Sync {
    async fn get_media_state(&self) -> CoreResult<MediaStateUpdate>;
    async fn send_media_action(&self, player_id: &str, action: MediaActionType) -> CoreResult<()>;
    async fn seek(&self, player_id: &str, position_ms: u64) -> CoreResult<()>;
    async fn get_volume(&self) -> CoreResult<VolumeUpdate>;
    async fn set_volume(
        &self,
        level: Option<f32>,
        muted: Option<bool>,
        delta: Option<f32>,
    ) -> CoreResult<VolumeUpdate>;
}

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// OS-specific command execution for Preset and opt-in One-Shot commands.
#[async_trait]
pub trait CommandBackend: Send + Sync {
    async fn run_preset(
        &self,
        program: &str,
        args: &[String],
        timeout_secs: u32,
    ) -> CoreResult<CommandOutput>;

    async fn run_oneshot(&self, command: &str, timeout_secs: u32) -> CoreResult<CommandOutput>;
}
