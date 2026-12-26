use std::sync::Arc;
use std::time::{Duration, Instant};

use ashpd::desktop::remote_desktop::{Axis, DeviceType, KeyState, RemoteDesktop};
use ashpd::desktop::{PersistMode, Session};
use async_trait::async_trait;
use phone_connect_core::config::{AppConfig, ConfigStore};
use phone_connect_core::error::{CoreError, CoreResult};
use phone_connect_core::os::InputBackend;
use phone_connect_core::proto::{MouseButton, MouseButtonAction, PresentationCommand};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

// Linux evdev button codes (from linux/input-event-codes.h)
const BTN_LEFT: i32 = 0x110;
const BTN_RIGHT: i32 = 0x111;
const BTN_MIDDLE: i32 = 0x112;

// XKB keysyms (from xkbcommon-keysyms.h)
const XKB_KEY_ESCAPE: i32 = 0xff1b;
const XKB_KEY_LEFT: i32 = 0xff51;
const XKB_KEY_RIGHT: i32 = 0xff53;
const XKB_KEY_F5: i32 = 0xffc2;
const XKB_KEY_SHIFT_L: i32 = 0xffe1;
const XKB_KEY_B: i32 = 0x0062;

struct ActivePortalSession {
    proxy: RemoteDesktop<'static>,
    session: Session<'static, RemoteDesktop<'static>>,
    last_activity: Instant,
}

/// Fedora KDE (Wayland) `InputBackend` backed by `xdg-desktop-portal` RemoteDesktop.
///
/// The portal session is initialized lazily on first input event so the KDE
/// permission dialog is only shown when the user actually uses Remote Mouse or
/// Presentation Remote, and the returned `restore_token` is persisted in `AppConfig`
/// so subsequent launches don't re-prompt.
pub struct WaylandPortalInputBackend {
    config: Arc<RwLock<AppConfig>>,
    store: ConfigStore,
    state: Mutex<Option<ActivePortalSession>>,
}

impl WaylandPortalInputBackend {
    pub fn new(config: Arc<RwLock<AppConfig>>, store: ConfigStore) -> Self {
        Self {
            config,
            store,
            state: Mutex::new(None),
        }
    }

    async fn ensure_session<'a>(
        &self,
        guard: &'a mut Option<ActivePortalSession>,
    ) -> CoreResult<&'a ActivePortalSession> {
        if guard.is_none() {
            let saved_token = self.config.read().await.wayland_restore_token.clone();

            let proxy = RemoteDesktop::new()
                .await
                .map_err(|e| CoreError::OsBackend(format!("RemoteDesktop portal unavailable: {e}")))?;
            let session = proxy
                .create_session()
                .await
                .map_err(|e| CoreError::OsBackend(format!("RemoteDesktop create_session failed: {e}")))?;

            proxy
                .select_devices(
                    &session,
                    DeviceType::Pointer | DeviceType::Keyboard,
                    saved_token.as_deref(),
                    PersistMode::ExplicitlyRevoked,
                )
                .await
                .map_err(|e| CoreError::OsBackend(format!("RemoteDesktop select_devices failed: {e}")))?;

            let response = proxy
                .start(&session, None)
                .await
                .map_err(|e| CoreError::OsBackend(format!("RemoteDesktop start failed: {e}")))?
                .response()
                .map_err(|e| CoreError::OsBackend(format!("RemoteDesktop permission denied: {e}")))?;

            if let Some(new_token) = response.restore_token() {
                let mut cfg = self.config.write().await;
                if cfg.wayland_restore_token.as_deref() != Some(new_token) {
                    cfg.wayland_restore_token = Some(new_token.to_string());
                    if let Err(e) = self.store.save(&cfg) {
                        warn!(error = %e, "Failed to persist wayland_restore_token");
                    } else {
                        info!("Saved xdg-desktop-portal RemoteDesktop restore_token");
                    }
                }
            }

            info!("Wayland xdg-desktop-portal RemoteDesktop session active");
            *guard = Some(ActivePortalSession {
                proxy,
                session,
                last_activity: Instant::now(),
            });
        }

        let active = guard.as_mut().expect("portal session initialized");
        active.last_activity = Instant::now();
        Ok(active)
    }

    async fn tap_keysym(&self, keysym: i32) -> CoreResult<()> {
        let mut guard = self.state.lock().await;
        let active = self.ensure_session(&mut guard).await?;
        active
            .proxy
            .notify_keyboard_keysym(&active.session, keysym, KeyState::Pressed)
            .await
            .map_err(|e| CoreError::OsBackend(format!("notify_keyboard_keysym down failed: {e}")))?;
        active
            .proxy
            .notify_keyboard_keysym(&active.session, keysym, KeyState::Released)
            .await
            .map_err(|e| CoreError::OsBackend(format!("notify_keyboard_keysym up failed: {e}")))?;
        Ok(())
    }
}

#[async_trait]
impl InputBackend for WaylandPortalInputBackend {
    async fn move_mouse(&self, dx: f32, dy: f32) -> CoreResult<()> {
        let mut guard = self.state.lock().await;
        let active = self.ensure_session(&mut guard).await?;
        active
            .proxy
            .notify_pointer_motion(&active.session, dx as f64, dy as f64)
            .await
            .map_err(|e| CoreError::OsBackend(format!("notify_pointer_motion failed: {e}")))?;
        Ok(())
    }

    async fn mouse_button(&self, button: MouseButton, action: MouseButtonAction) -> CoreResult<()> {
        let code = match button {
            MouseButton::Left => BTN_LEFT,
            MouseButton::Right => BTN_RIGHT,
            MouseButton::Middle => BTN_MIDDLE,
            MouseButton::Unspecified => return Ok(()),
        };

        let mut guard = self.state.lock().await;
        let active = self.ensure_session(&mut guard).await?;

        match action {
            MouseButtonAction::Down => {
                active
                    .proxy
                    .notify_pointer_button(&active.session, code, KeyState::Pressed)
                    .await
                    .map_err(|e| CoreError::OsBackend(format!("pointer button down failed: {e}")))?;
            }
            MouseButtonAction::Up => {
                active
                    .proxy
                    .notify_pointer_button(&active.session, code, KeyState::Released)
                    .await
                    .map_err(|e| CoreError::OsBackend(format!("pointer button up failed: {e}")))?;
            }
            MouseButtonAction::Click => {
                active
                    .proxy
                    .notify_pointer_button(&active.session, code, KeyState::Pressed)
                    .await
                    .map_err(|e| CoreError::OsBackend(format!("pointer click down failed: {e}")))?;
                active
                    .proxy
                    .notify_pointer_button(&active.session, code, KeyState::Released)
                    .await
                    .map_err(|e| CoreError::OsBackend(format!("pointer click up failed: {e}")))?;
            }
            MouseButtonAction::Unspecified => {}
        }

        Ok(())
    }

    async fn scroll(&self, dx: f32, dy: f32) -> CoreResult<()> {
        let mut guard = self.state.lock().await;
        let active = self.ensure_session(&mut guard).await?;

        if dy.abs() > f32::EPSILON {
            active
                .proxy
                .notify_pointer_axis_discrete(&active.session, Axis::Vertical, dy.round() as i32)
                .await
                .map_err(|e| CoreError::OsBackend(format!("vertical scroll failed: {e}")))?;
        }
        if dx.abs() > f32::EPSILON {
            active
                .proxy
                .notify_pointer_axis_discrete(&active.session, Axis::Horizontal, dx.round() as i32)
                .await
                .map_err(|e| CoreError::OsBackend(format!("horizontal scroll failed: {e}")))?;
        }
        Ok(())
    }

    async fn presentation_command(&self, cmd: PresentationCommand) -> CoreResult<()> {
        debug!(?cmd, "Executing Wayland presentation command");
        match cmd {
            PresentationCommand::Next => self.tap_keysym(XKB_KEY_RIGHT).await,
            PresentationCommand::Prev => self.tap_keysym(XKB_KEY_LEFT).await,
            PresentationCommand::Start => self.tap_keysym(XKB_KEY_F5).await,
            PresentationCommand::StartCurrent => {
                let mut guard = self.state.lock().await;
                let active = self.ensure_session(&mut guard).await?;
                active
                    .proxy
                    .notify_keyboard_keysym(&active.session, XKB_KEY_SHIFT_L, KeyState::Pressed)
                    .await
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
                active
                    .proxy
                    .notify_keyboard_keysym(&active.session, XKB_KEY_F5, KeyState::Pressed)
                    .await
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
                active
                    .proxy
                    .notify_keyboard_keysym(&active.session, XKB_KEY_F5, KeyState::Released)
                    .await
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
                active
                    .proxy
                    .notify_keyboard_keysym(&active.session, XKB_KEY_SHIFT_L, KeyState::Released)
                    .await
                    .map_err(|e| CoreError::OsBackend(e.to_string()))?;
                Ok(())
            }
            PresentationCommand::Exit => self.tap_keysym(XKB_KEY_ESCAPE).await,
            PresentationCommand::BlackScreen => self.tap_keysym(XKB_KEY_B).await,
            PresentationCommand::Unspecified => Ok(()),
        }
    }

    async fn release_session(&self) -> CoreResult<()> {
        let active = self.state.lock().await.take();
        if let Some(s) = active {
            if let Err(e) = s.session.close().await {
                warn!(error = %e, "Failed to close xdg-desktop-portal RemoteDesktop session");
            } else {
                info!("Closed xdg-desktop-portal RemoteDesktop session");
            }
        }
        Ok(())
    }

    async fn release_if_idle(&self, max_idle: Duration) -> CoreResult<()> {
        let expired = {
            let mut guard = self.state.lock().await;
            match guard.as_ref() {
                Some(s) if s.last_activity.elapsed() >= max_idle => guard.take(),
                _ => None,
            }
        };
        if let Some(s) = expired {
            if let Err(e) = s.session.close().await {
                warn!(error = %e, "Failed to close idle RemoteDesktop session");
            } else {
                info!("Closed idle xdg-desktop-portal RemoteDesktop session after timeout");
            }
        }
        Ok(())
    }
}
