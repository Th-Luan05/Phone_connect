use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use phone_connect_core::config::{now_ms, AppConfig};
use phone_connect_core::error::CoreResult;
use phone_connect_core::file_transfer::FileTransferManager;
use phone_connect_core::os::{ClipboardBackend, CommandBackend, InputBackend, MediaBackend};
use phone_connect_core::proto::{
    command_exec_request, envelope, media_command, mouse_event, CommandExecResponse,
    CommandListResponse, Envelope, ErrorMessage, MediaActionType, MouseButton, MouseButtonAction,
    NotificationDismiss, NotificationEvent, NotificationReplyResponse, PhoneTelemetryUpdate,
    PresentationCommand, PresetCommand, StorageStatusUpdate,
};
use phone_connect_core::server::{ControlHandler, PeerSessionInfo};
use tokio::sync::{broadcast, RwLock};
use tracing::{debug, warn};

use crate::clipboard_sync::ClipboardGuard;
use crate::notifications::NotificationDeduplicator;
use crate::subscriptions::SubscriptionState;
use crate::vfs::VfsClient;

/// Events emitted by `DesktopControlHandler` for the Desktop UI (Tauri).
#[derive(Debug, Clone)]
pub enum DesktopUiEvent {
    PhoneConnected {
        device_id: String,
        device_name: String,
        peer_ip: String,
    },
    PhoneDisconnected {
        device_id: Option<String>,
    },
    PhoneTelemetry(PhoneTelemetryUpdate),
    FindPhoneStatus { ringing: bool },
    NotificationReceived(NotificationEvent),
    NotificationDismissed(NotificationDismiss),
    NotificationReplyResult(NotificationReplyResponse),
    StorageStatusUpdated(StorageStatusUpdate),
    ClientSubscriptionUpdated,
}

/// Routes authenticated Control Channel `Envelope` payloads to the Desktop OS
/// backends (Input, Clipboard, Media, File Transfer, Remote Command, Telemetry, Find Phone, Notifications, VFS).
pub struct DesktopControlHandler {
    config: Arc<RwLock<AppConfig>>,
    input: Arc<dyn InputBackend>,
    clipboard: Arc<dyn ClipboardBackend>,
    clipboard_guard: Arc<ClipboardGuard>,
    media: Arc<dyn MediaBackend>,
    command: Arc<dyn CommandBackend>,
    file_transfer: Arc<FileTransferManager>,
    vfs_client: Arc<VfsClient>,
    notification_dedup: Arc<NotificationDeduplicator>,
    subscriptions: Arc<SubscriptionState>,
    ui_events_tx: broadcast::Sender<DesktopUiEvent>,
    next_id: AtomicU64,
}

impl DesktopControlHandler {
    pub fn new(
        config: Arc<RwLock<AppConfig>>,
        input: Arc<dyn InputBackend>,
        clipboard: Arc<dyn ClipboardBackend>,
        clipboard_guard: Arc<ClipboardGuard>,
        media: Arc<dyn MediaBackend>,
        command: Arc<dyn CommandBackend>,
        file_transfer: Arc<FileTransferManager>,
    ) -> Self {
        Self::with_vfs(
            config,
            input,
            clipboard,
            clipboard_guard,
            media,
            command,
            file_transfer,
            Arc::new(VfsClient::new()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_vfs(
        config: Arc<RwLock<AppConfig>>,
        input: Arc<dyn InputBackend>,
        clipboard: Arc<dyn ClipboardBackend>,
        clipboard_guard: Arc<ClipboardGuard>,
        media: Arc<dyn MediaBackend>,
        command: Arc<dyn CommandBackend>,
        file_transfer: Arc<FileTransferManager>,
        vfs_client: Arc<VfsClient>,
    ) -> Self {
        let (ui_events_tx, _) = broadcast::channel(64);
        Self {
            config,
            input,
            clipboard,
            clipboard_guard,
            media,
            command,
            file_transfer,
            vfs_client,
            notification_dedup: Arc::new(NotificationDeduplicator::new()),
            subscriptions: Arc::new(SubscriptionState::new()),
            ui_events_tx,
            next_id: AtomicU64::new(1000),
        }
    }

    pub fn vfs_client(&self) -> Arc<VfsClient> {
        Arc::clone(&self.vfs_client)
    }

    pub fn subscriptions(&self) -> Arc<SubscriptionState> {
        Arc::clone(&self.subscriptions)
    }

    pub fn subscribe_ui_events(&self) -> broadcast::Receiver<DesktopUiEvent> {
        self.ui_events_tx.subscribe()
    }

    fn make_reply(&self, payload: envelope::Payload) -> Envelope {
        Envelope {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            timestamp_ms: now_ms(),
            payload: Some(payload),
        }
    }
}

#[async_trait]
impl ControlHandler for DesktopControlHandler {
    async fn handle_envelope(
        &self,
        _session: &PeerSessionInfo,
        envelope: Envelope,
    ) -> CoreResult<Option<Envelope>> {
        let ref_id = envelope.id;
        let Some(payload) = envelope.payload else {
            return Ok(None);
        };

        match payload {
            // ----------------------------------------------------------------
            // 3.3 Clipboard Sync (Android -> Desktop, SHA-256 Echo-Loop Guard)
            // ----------------------------------------------------------------
            envelope::Payload::ClipboardSync(sync) => {
                if let Err(e) = self
                    .clipboard_guard
                    .apply_remote(self.clipboard.as_ref(), &sync)
                    .await
                {
                    return Ok(Some(self.make_reply(envelope::Payload::Error(ErrorMessage {
                        code: 413,
                        message: e.to_string(),
                        ref_envelope_id: ref_id,
                    }))));
                }
                Ok(None)
            }

            // ----------------------------------------------------------------
            // 3.1 Remote Mouse & Presentation
            // ----------------------------------------------------------------
            envelope::Payload::MouseEvent(ev) => {
                if let Some(inner) = ev.event {
                    let res = match inner {
                        mouse_event::Event::Move(m) => self.input.move_mouse(m.dx, m.dy).await,
                        mouse_event::Event::Button(b) => {
                            let btn = MouseButton::try_from(b.button)
                                .unwrap_or(MouseButton::Unspecified);
                            let act = MouseButtonAction::try_from(b.action)
                                .unwrap_or(MouseButtonAction::Unspecified);
                            self.input.mouse_button(btn, act).await
                        }
                        mouse_event::Event::Scroll(s) => self.input.scroll(s.dx, s.dy).await,
                    };
                    if let Err(e) = res {
                        warn!(error = %e, "MouseEvent dispatch failed");
                    }
                }
                Ok(None)
            }
            envelope::Payload::PresentationAction(act) => {
                let cmd = PresentationCommand::try_from(act.command)
                    .unwrap_or(PresentationCommand::Unspecified);
                if let Err(e) = self.input.presentation_command(cmd).await {
                    return Ok(Some(self.make_reply(envelope::Payload::Error(ErrorMessage {
                        code: 500,
                        message: e.to_string(),
                        ref_envelope_id: ref_id,
                    }))));
                }
                Ok(None)
            }

            // ----------------------------------------------------------------
            // 3.2 Media Control & System Volume
            // ----------------------------------------------------------------
            envelope::Payload::MediaCommand(cmd) => {
                if let Some(inner) = cmd.command {
                    let res = match inner {
                        media_command::Command::Action(a) => {
                            let act = MediaActionType::try_from(a)
                                .unwrap_or(MediaActionType::MediaActionUnspecified);
                            self.media.send_media_action(&cmd.player_id, act).await
                        }
                        media_command::Command::SeekPositionMs(pos) => {
                            self.media.seek(&cmd.player_id, pos).await
                        }
                        media_command::Command::SelectActive(_) => Ok(()),
                    };
                    if let Err(e) = res {
                        return Ok(Some(self.make_reply(envelope::Payload::Error(ErrorMessage {
                            code: 500,
                            message: e.to_string(),
                            ref_envelope_id: ref_id,
                        }))));
                    }
                }
                match self.media.get_media_state().await {
                    Ok(state) => Ok(Some(self.make_reply(envelope::Payload::MediaStateUpdate(state)))),
                    Err(e) => {
                        debug!(error = %e, "get_media_state failed after MediaCommand");
                        Ok(None)
                    }
                }
            }
            envelope::Payload::VolumeSet(vol) => {
                match self.media.set_volume(vol.level, vol.muted, vol.delta).await {
                    Ok(updated) => Ok(Some(self.make_reply(envelope::Payload::VolumeUpdate(updated)))),
                    Err(e) => Ok(Some(self.make_reply(envelope::Payload::Error(ErrorMessage {
                        code: 500,
                        message: e.to_string(),
                        ref_envelope_id: ref_id,
                    })))),
                }
            }

            // ----------------------------------------------------------------
            // 3.4 File Transfer (Control Channel Offer / Cancel)
            // ----------------------------------------------------------------
            envelope::Payload::FileOffer(offer) => {
                let ack = self.file_transfer.handle_file_offer(offer).await?;
                Ok(Some(self.make_reply(envelope::Payload::FileOfferAck(ack))))
            }
            envelope::Payload::FileCancel(cancel) => {
                self.file_transfer.handle_file_cancel(cancel).await;
                Ok(None)
            }

            // ----------------------------------------------------------------
            // 3.5 Remote Command (Presets + Opt-in One-Shot)
            // ----------------------------------------------------------------
            envelope::Payload::CommandListRequest(_) => {
                let cfg = self.config.read().await;
                let presets = cfg
                    .preset_commands
                    .iter()
                    .map(|p| PresetCommand {
                        command_id: p.command_id.clone(),
                        name: p.name.clone(),
                        description: p.description.clone(),
                        icon: p.icon.clone(),
                        require_confirm: p.require_confirm,
                    })
                    .collect();
                Ok(Some(self.make_reply(envelope::Payload::CommandListResponse(
                    CommandListResponse {
                        presets,
                        oneshot_enabled: cfg.allow_oneshot_commands,
                    },
                ))))
            }
            envelope::Payload::CommandExecRequest(req) => {
                let (allow_oneshot, default_timeout, preset_match) = {
                    let cfg = self.config.read().await;
                    let preset = match &req.target {
                        Some(command_exec_request::Target::PresetCommandId(id)) => cfg
                            .preset_commands
                            .iter()
                            .find(|p| &p.command_id == id)
                            .cloned(),
                        _ => None,
                    };
                    (cfg.allow_oneshot_commands, cfg.oneshot_timeout_secs, preset)
                };

                let timeout = if req.timeout_secs > 0 {
                    req.timeout_secs.min(default_timeout.max(1))
                } else {
                    default_timeout
                };

                let resp = match req.target {
                    Some(command_exec_request::Target::PresetCommandId(id)) => {
                        if let Some(preset) = preset_match {
                            match self
                                .command
                                .run_preset(&preset.program, &preset.args, timeout)
                                .await
                            {
                                Ok(out) => CommandExecResponse {
                                    executed: true,
                                    exit_code: out.exit_code,
                                    stdout_text: out.stdout,
                                    stderr_text: out.stderr,
                                    error_message: String::new(),
                                },
                                Err(e) => CommandExecResponse {
                                    executed: false,
                                    exit_code: -1,
                                    stdout_text: String::new(),
                                    stderr_text: String::new(),
                                    error_message: e.to_string(),
                                },
                            }
                        } else {
                            CommandExecResponse {
                                executed: false,
                                exit_code: -1,
                                stdout_text: String::new(),
                                stderr_text: String::new(),
                                error_message: format!("Unknown preset command: {id}"),
                            }
                        }
                    }
                    Some(command_exec_request::Target::OneshotCommand(cmd_str)) => {
                        if !allow_oneshot {
                            CommandExecResponse {
                                executed: false,
                                exit_code: -1,
                                stdout_text: String::new(),
                                stderr_text: String::new(),
                                error_message:
                                    "One-shot commands are disabled in Desktop settings".into(),
                            }
                        } else {
                            match self.command.run_oneshot(&cmd_str, timeout).await {
                                Ok(out) => CommandExecResponse {
                                    executed: true,
                                    exit_code: out.exit_code,
                                    stdout_text: out.stdout,
                                    stderr_text: out.stderr,
                                    error_message: String::new(),
                                },
                                Err(e) => CommandExecResponse {
                                    executed: false,
                                    exit_code: -1,
                                    stdout_text: String::new(),
                                    stderr_text: String::new(),
                                    error_message: e.to_string(),
                                },
                            }
                        }
                    }
                    None => CommandExecResponse {
                        executed: false,
                        exit_code: -1,
                        stdout_text: String::new(),
                        stderr_text: String::new(),
                        error_message: "Missing command target".into(),
                    },
                };

                Ok(Some(
                    self.make_reply(envelope::Payload::CommandExecResponse(resp)),
                ))
            }

            // ----------------------------------------------------------------
            // 6.2 & 6.3 Find My Phone Status & Phone Telemetry
            // ----------------------------------------------------------------
            envelope::Payload::PhoneTelemetry(telemetry) => {
                let _ = self
                    .ui_events_tx
                    .send(DesktopUiEvent::PhoneTelemetry(telemetry));
                Ok(None)
            }
            envelope::Payload::FindPhoneStatus(status) => {
                let _ = self.ui_events_tx.send(DesktopUiEvent::FindPhoneStatus {
                    ringing: status.ringing,
                });
                Ok(None)
            }

            // ----------------------------------------------------------------
            // 6.4 & 6.5 Two-Way Notifications & Inline Reply
            // ----------------------------------------------------------------
            envelope::Payload::NotificationEvent(notif) => {
                let (local_id, blocked) = {
                    let cfg = self.config.read().await;
                    (cfg.device_id.clone(), cfg.blocked_notification_apps.clone())
                };
                if self
                    .notification_dedup
                    .accept(&local_id, &notif, &blocked)
                    .await
                {
                    let _ = self
                        .ui_events_tx
                        .send(DesktopUiEvent::NotificationReceived(notif));
                }
                Ok(None)
            }
            envelope::Payload::NotificationDismiss(dismiss) => {
                self.notification_dedup
                    .forget(&dismiss.notification_key)
                    .await;
                let _ = self
                    .ui_events_tx
                    .send(DesktopUiEvent::NotificationDismissed(dismiss));
                Ok(None)
            }
            envelope::Payload::NotificationReplyResponse(resp) => {
                let _ = self
                    .ui_events_tx
                    .send(DesktopUiEvent::NotificationReplyResult(resp));
                Ok(None)
            }

            // ----------------------------------------------------------------
            // 6.6 On-Demand Feature Subscription (Android -> Desktop)
            // ----------------------------------------------------------------
            envelope::Payload::FeatureSubscription(sub) => {
                debug!(
                    media_live = sub.media_live,
                    pc_telemetry_live = sub.pc_telemetry_live,
                    input_active = sub.input_active,
                    "Updated Android feature subscriptions"
                );
                self.subscriptions
                    .set_from_android(sub.media_live, sub.pc_telemetry_live);
                if !sub.input_active {
                    let _ = self.input.release_session().await;
                }
                let _ = self
                    .ui_events_tx
                    .send(DesktopUiEvent::ClientSubscriptionUpdated);
                Ok(None)
            }

            // ----------------------------------------------------------------
            // 6.7 Phone Storage Virtual Filesystem (Dolphin FUSE / Win11 WebDAV)
            // ----------------------------------------------------------------
            envelope::Payload::StorageStatus(status) => {
                let _ = self
                    .ui_events_tx
                    .send(DesktopUiEvent::StorageStatusUpdated(status));
                Ok(None)
            }
            envelope::Payload::VfsResponse(resp) => {
                self.vfs_client.complete_response(resp).await;
                Ok(None)
            }

            other => {
                debug!(?other, "Unhandled Control Channel payload");
                Ok(None)
            }
        }
    }

    async fn on_session_connected(&self, session: &PeerSessionInfo) {
        let _ = self.ui_events_tx.send(DesktopUiEvent::PhoneConnected {
            device_id: session.device_id.clone().unwrap_or_default(),
            device_name: session
                .device_name
                .clone()
                .unwrap_or_else(|| "Android".to_string()),
            peer_ip: session.peer_addr.ip().to_string(),
        });
    }

    async fn on_session_disconnected(&self, session: &PeerSessionInfo) {
        self.vfs_client.cancel_all_pending().await;
        self.subscriptions.set_from_android(false, false);
        let _ = self.input.release_session().await;
        let _ = self.ui_events_tx.send(DesktopUiEvent::PhoneDisconnected {
            device_id: session.device_id.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::AtomicUsize;

    use phone_connect_core::config::PresetCommandConfig;
    use phone_connect_core::file_transfer::sha256_bytes;
    use phone_connect_core::proto::{
        ClipboardSync, CommandExecRequest, CommandListRequest, MediaStateUpdate, VolumeUpdate,
    };
    use phone_connect_core::MAX_CLIPBOARD_BYTES;
    use tokio::sync::Mutex;

    use crate::command::SubprocessCommandBackend;

    struct MockInput;
    #[async_trait]
    impl InputBackend for MockInput {
        async fn move_mouse(&self, _dx: f32, _dy: f32) -> CoreResult<()> {
            Ok(())
        }
        async fn mouse_button(&self, _b: MouseButton, _a: MouseButtonAction) -> CoreResult<()> {
            Ok(())
        }
        async fn scroll(&self, _dx: f32, _dy: f32) -> CoreResult<()> {
            Ok(())
        }
        async fn presentation_command(&self, _c: PresentationCommand) -> CoreResult<()> {
            Ok(())
        }
    }

    struct MockMedia;
    #[async_trait]
    impl MediaBackend for MockMedia {
        async fn get_media_state(&self) -> CoreResult<MediaStateUpdate> {
            Ok(MediaStateUpdate::default())
        }
        async fn send_media_action(&self, _p: &str, _a: MediaActionType) -> CoreResult<()> {
            Ok(())
        }
        async fn seek(&self, _p: &str, _pos: u64) -> CoreResult<()> {
            Ok(())
        }
        async fn get_volume(&self) -> CoreResult<VolumeUpdate> {
            Ok(VolumeUpdate::default())
        }
        async fn set_volume(
            &self,
            _l: Option<f32>,
            _m: Option<bool>,
            _d: Option<f32>,
        ) -> CoreResult<VolumeUpdate> {
            Ok(VolumeUpdate::default())
        }
    }

    #[derive(Default)]
    struct MockClipboard {
        text: Mutex<Option<String>>,
        writes: AtomicUsize,
    }

    #[async_trait]
    impl ClipboardBackend for MockClipboard {
        async fn get_text(&self) -> CoreResult<Option<String>> {
            Ok(self.text.lock().await.clone())
        }
        async fn set_text(&self, text: &str) -> CoreResult<()> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            *self.text.lock().await = Some(text.to_string());
            Ok(())
        }
    }

    fn dummy_session() -> PeerSessionInfo {
        PeerSessionInfo {
            peer_addr: std::net::SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345),
            cert_fingerprint_sha256: "abc".into(),
            device_id: Some("android-1".into()),
            device_name: Some("Pixel".into()),
            is_trusted: true,
        }
    }

    #[tokio::test]
    async fn clipboard_sync_prevents_echo_loop_and_rejects_oversized() {
        let mut cfg = AppConfig::default();
        cfg.allow_oneshot_commands = false;
        let config = Arc::new(RwLock::new(cfg));
        let clipboard = Arc::new(MockClipboard::default());
        let guard = Arc::new(ClipboardGuard::new());
        let ft = Arc::new(FileTransferManager::new(Arc::clone(&config), 45680));

        let handler = DesktopControlHandler::new(
            Arc::clone(&config),
            Arc::new(MockInput),
            clipboard.clone(),
            Arc::clone(&guard),
            Arc::new(MockMedia),
            Arc::new(SubprocessCommandBackend),
            ft,
        );

        let session = dummy_session();
        let text = "https://fedoraproject.org";
        let hash = sha256_bytes(text.as_bytes());

        // 1. Incoming from Android writes once
        let reply1 = handler
            .handle_envelope(
                &session,
                Envelope {
                    id: 1,
                    timestamp_ms: 0,
                    payload: Some(envelope::Payload::ClipboardSync(ClipboardSync {
                        text: text.into(),
                        sha256: hash.clone(),
                        origin_device_id: "android-1".into(),
                        is_url: true,
                    })),
                },
            )
            .await
            .unwrap();
        assert!(reply1.is_none());
        assert_eq!(clipboard.writes.load(Ordering::Relaxed), 1);

        // 2. Local watcher sees the same clipboard text -> suppressed (no echo back!)
        assert!(guard.check_local_change("desktop-1", text).await.is_none());

        // 3. Duplicate incoming with same hash -> suppressed
        let _ = handler
            .handle_envelope(
                &session,
                Envelope {
                    id: 2,
                    timestamp_ms: 0,
                    payload: Some(envelope::Payload::ClipboardSync(ClipboardSync {
                        text: text.into(),
                        sha256: hash,
                        origin_device_id: "android-1".into(),
                        is_url: true,
                    })),
                },
            )
            .await
            .unwrap();
        assert_eq!(clipboard.writes.load(Ordering::Relaxed), 1);

        // 4. Oversized > 1MB returns 413 Error
        let big = "a".repeat(MAX_CLIPBOARD_BYTES + 1);
        let err_reply = handler
            .handle_envelope(
                &session,
                Envelope {
                    id: 3,
                    timestamp_ms: 0,
                    payload: Some(envelope::Payload::ClipboardSync(ClipboardSync {
                        text: big,
                        sha256: String::new(),
                        origin_device_id: "android-1".into(),
                        is_url: false,
                    })),
                },
            )
            .await
            .unwrap()
            .unwrap();
        match err_reply.payload {
            Some(envelope::Payload::Error(e)) => assert_eq!(e.code, 413),
            other => panic!("Expected 413 Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn remote_command_presets_and_opt_in_oneshot() {
        let mut cfg = AppConfig::default();
        cfg.allow_oneshot_commands = false;
        cfg.preset_commands = vec![PresetCommandConfig {
            command_id: "say_hi".into(),
            name: "Say Hi".into(),
            description: "Echo hi".into(),
            icon: "terminal".into(),
            program: "echo".into(),
            args: vec!["preset_ok".into()],
            require_confirm: false,
        }];
        let config = Arc::new(RwLock::new(cfg));
        let handler = DesktopControlHandler::new(
            Arc::clone(&config),
            Arc::new(MockInput),
            Arc::new(MockClipboard::default()),
            Arc::new(ClipboardGuard::new()),
            Arc::new(MockMedia),
            Arc::new(SubprocessCommandBackend),
            Arc::new(FileTransferManager::new(Arc::clone(&config), 45680)),
        );
        let session = dummy_session();

        // 1. List presets -> oneshot_enabled is false
        let list_reply = handler
            .handle_envelope(
                &session,
                Envelope {
                    id: 1,
                    timestamp_ms: 0,
                    payload: Some(envelope::Payload::CommandListRequest(CommandListRequest {})),
                },
            )
            .await
            .unwrap()
            .unwrap();
        match list_reply.payload {
            Some(envelope::Payload::CommandListResponse(r)) => {
                assert!(!r.oneshot_enabled);
                assert_eq!(r.presets.len(), 1);
                assert_eq!(r.presets[0].command_id, "say_hi");
            }
            other => panic!("Expected CommandListResponse, got {other:?}"),
        }

        // 2. Preset executes cleanly
        let preset_reply = handler
            .handle_envelope(
                &session,
                Envelope {
                    id: 2,
                    timestamp_ms: 0,
                    payload: Some(envelope::Payload::CommandExecRequest(CommandExecRequest {
                        target: Some(command_exec_request::Target::PresetCommandId(
                            "say_hi".into(),
                        )),
                        timeout_secs: 5,
                    })),
                },
            )
            .await
            .unwrap()
            .unwrap();
        match preset_reply.payload {
            Some(envelope::Payload::CommandExecResponse(r)) => {
                assert!(r.executed);
                assert_eq!(r.exit_code, 0);
                assert!(r.stdout_text.contains("preset_ok"));
            }
            other => panic!("Expected CommandExecResponse, got {other:?}"),
        }

        // 3. One-shot is blocked when allow_oneshot_commands == false
        let blocked = handler
            .handle_envelope(
                &session,
                Envelope {
                    id: 3,
                    timestamp_ms: 0,
                    payload: Some(envelope::Payload::CommandExecRequest(CommandExecRequest {
                        target: Some(command_exec_request::Target::OneshotCommand(
                            "echo sneaky".into(),
                        )),
                        timeout_secs: 5,
                    })),
                },
            )
            .await
            .unwrap()
            .unwrap();
        match blocked.payload {
            Some(envelope::Payload::CommandExecResponse(r)) => {
                assert!(!r.executed);
                assert!(r.error_message.contains("disabled"));
            }
            other => panic!("Expected blocked CommandExecResponse, got {other:?}"),
        }

        // 4. Enable opt-in one-shot -> succeeds
        config.write().await.allow_oneshot_commands = true;
        let allowed = handler
            .handle_envelope(
                &session,
                Envelope {
                    id: 4,
                    timestamp_ms: 0,
                    payload: Some(envelope::Payload::CommandExecRequest(CommandExecRequest {
                        target: Some(command_exec_request::Target::OneshotCommand(
                            "echo oneshot_ok".into(),
                        )),
                        timeout_secs: 5,
                    })),
                },
            )
            .await
            .unwrap()
            .unwrap();
        match allowed.payload {
            Some(envelope::Payload::CommandExecResponse(r)) => {
                assert!(r.executed);
                assert_eq!(r.exit_code, 0);
                assert!(r.stdout_text.contains("oneshot_ok"));
            }
            other => panic!("Expected allowed CommandExecResponse, got {other:?}"),
        }
    }
}
