#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use phone_connect_core::config::{now_ms, AppConfig, ConfigStore, PresetCommandConfig, TrustedDevice};
use phone_connect_core::discovery::{
    current_platform_label, local_lan_ipv4_addrs, DiscoveryService, LocalDiscoveryInfo,
};
use phone_connect_core::file_transfer::{DataServer, FileTransferManager};
use phone_connect_core::os::ClipboardBackend;
use phone_connect_core::pairing::{
    PairingManager, PendingPinApproval, QrPairingPayload, DEFAULT_QR_TTL_SECS,
};
use phone_connect_core::proto::{
    envelope, Envelope, FeatureSubscription, FindPhoneCommand, FindPhoneRequest,
    NotificationDismiss, NotificationEvent, NotificationReplyRequest, PhoneTelemetryUpdate,
};
use phone_connect_core::security::DeviceIdentity;
use phone_connect_core::server::ControlServer;
use phone_connect_os::clipboard_sync::ClipboardGuard;
use phone_connect_os::create_platform_backends;
use phone_connect_os::handler::{DesktopControlHandler, DesktopUiEvent};
use phone_connect_os::media_sync::spawn_media_watcher;
use phone_connect_os::notifications::DesktopNotificationBridge;
use phone_connect_os::telemetry::{spawn_telemetry_watcher, BatteryAlert, BatteryAlertTracker};
use phone_connect_os::vfs::{StorageMountManager, StorageMountStatus, VfsClient};
use phone_connect_os::vfs_cache::{VfsCache, VfsCacheStats};
use qrcode::render::svg;
use qrcode::QrCode;
use serde::Serialize;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tokio::sync::{mpsc, watch, Mutex, RwLock};
use tracing::{error, info};

#[derive(Debug, Clone, Serialize)]
struct ConnectedPhoneDto {
    device_id: String,
    device_name: String,
    peer_ip: String,
}

struct AppState {
    config: Arc<RwLock<AppConfig>>,
    store: ConfigStore,
    identity: DeviceIdentity,
    pairing: Arc<PairingManager>,
    clipboard: Arc<dyn ClipboardBackend>,
    clipboard_guard: Arc<ClipboardGuard>,
    discovery: Mutex<Option<Arc<DiscoveryService>>>,
    vfs_client: Arc<VfsClient>,
    storage_mount: Arc<StorageMountManager>,
    connected_phone: Mutex<Option<ConnectedPhoneDto>>,
    outbound_tx: Mutex<Option<tokio::sync::broadcast::Sender<Envelope>>>,
    notif_bridge: Mutex<Option<Arc<DesktopNotificationBridge>>>,
    notifications: Mutex<Vec<NotificationDto>>,
    phone_telemetry: Mutex<Option<PhoneTelemetryDto>>,
    window_visible: AtomicBool,
    control_port: u16,
    server_running: bool,
    pending_pin: Mutex<Option<PendingPinApproval>>,
    _shutdown_tx: watch::Sender<bool>,
}

#[derive(Debug, Clone, Serialize)]
struct NotificationDto {
    notification_key: String,
    app_package: String,
    app_name: String,
    title: String,
    text: String,
    posted_at_ms: u64,
    reply_id: String,
    reply_placeholder: String,
    dismissible: bool,
}

impl From<&NotificationEvent> for NotificationDto {
    fn from(n: &NotificationEvent) -> Self {
        Self {
            notification_key: n.notification_key.clone(),
            app_package: n.app_package.clone(),
            app_name: n.app_name.clone(),
            title: n.title.clone(),
            text: n.text.clone(),
            posted_at_ms: n.posted_at_ms,
            reply_id: n.reply_id.clone(),
            reply_placeholder: n.reply_placeholder.clone(),
            dismissible: n.dismissible,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct NotificationReplyResultDto {
    reply_id: String,
    success: bool,
    error_message: String,
}

#[derive(Debug, Clone, Serialize)]
struct PhoneTelemetryDto {
    battery_percent: u32,
    is_charging: bool,
    wifi_ssid: String,
    wifi_rssi_dbm: i32,
    ram_free_bytes: u64,
    ram_total_bytes: u64,
}

impl From<PhoneTelemetryUpdate> for PhoneTelemetryDto {
    fn from(t: PhoneTelemetryUpdate) -> Self {
        Self {
            battery_percent: t.battery_percent,
            is_charging: t.is_charging,
            wifi_ssid: t.wifi_ssid,
            wifi_rssi_dbm: t.wifi_rssi_dbm,
            ram_free_bytes: t.ram_free_bytes,
            ram_total_bytes: t.ram_total_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct StatusResponse {
    server_running: bool,
    device_id: String,
    device_name: String,
    control_port: u16,
    data_port: u16,
    lan_ips: Vec<String>,
    cert_fingerprint_sha256: String,
    download_dir: String,
    allow_oneshot_commands: bool,
    auto_mount_storage: bool,
    autostart_enabled: bool,
    connected_phone: Option<ConnectedPhoneDto>,
    trusted_devices: Vec<TrustedDevice>,
}

#[derive(Debug, Clone, Serialize)]
struct QrPairingResponse {
    payload: QrPairingPayload,
    svg: String,
}

#[derive(Debug, Clone, Serialize)]
struct PinApprovalEvent {
    device_id: String,
    device_name: String,
    cert_fingerprint_sha256: String,
    sas_pin: String,
}

#[tauri::command]
async fn get_status(state: State<'_, Arc<AppState>>) -> Result<StatusResponse, String> {
    let cfg = state.config.read().await;
    let lan_ips = local_lan_ipv4_addrs()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect();
    let connected_phone = state.connected_phone.lock().await.clone();

    Ok(StatusResponse {
        server_running: state.server_running,
        device_id: cfg.device_id.clone(),
        device_name: cfg.device_name.clone(),
        control_port: state.control_port,
        data_port: cfg.data_port,
        lan_ips,
        cert_fingerprint_sha256: state.identity.fingerprint_sha256.clone(),
        download_dir: cfg.download_dir.display().to_string(),
        allow_oneshot_commands: cfg.allow_oneshot_commands,
        auto_mount_storage: cfg.auto_mount_storage,
        autostart_enabled: is_autostart_enabled(),
        connected_phone,
        trusted_devices: cfg.trusted_devices.clone(),
    })
}

#[tauri::command]
async fn send_connect_signal(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    send_connect_signal_inner(&state, true).await
}

async fn send_connect_signal_inner(state: &Arc<AppState>, force_switch: bool) -> Result<String, String> {
    let discovery = state
        .discovery
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Dịch vụ Discovery chưa sẵn sàng".to_string())?;
    let (device_name, target_ips, trusted_count) = {
        let cfg = state.config.read().await;
        (
            cfg.device_name.clone(),
            cfg.trusted_last_ips(),
            cfg.trusted_devices.len(),
        )
    };
    if trusted_count == 0 {
        return Err("Chưa có điện thoại nào được ghép đôi".into());
    }
    discovery
        .send_connect_signal(force_switch, &target_ips, Some(&device_name))
        .await
        .map_err(|e| format!("Không gửi được tín hiệu kết nối: {e}"))?;
    Ok(format!(
        "Đã gửi tín hiệu kết nối tới điện thoại (Broadcast + {} IP đã lưu)",
        target_ips.len()
    ))
}

#[tauri::command]
async fn get_storage_status(state: State<'_, Arc<AppState>>) -> Result<StorageMountStatus, String> {
    Ok(state.storage_mount.status().await)
}

#[tauri::command]
async fn mount_phone_storage(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
) -> Result<StorageMountStatus, String> {
    let phone = state
        .connected_phone
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Chưa có điện thoại nào đang kết nối".to_string())?;
    let cur = state.storage_mount.status().await;
    if !cur.available_on_phone {
        return Err(cur
            .last_error
            .unwrap_or_else(|| "Điện thoại chưa bật chia sẻ bộ nhớ hoặc chưa cấp quyền All Files Access".into()));
    }
    let mounted = state
        .storage_mount
        .mount(&phone.device_name, cur.read_only)
        .await?;
    let _ = app.emit("storage-status-changed", mounted.clone());
    Ok(mounted)
}

#[tauri::command]
async fn unmount_phone_storage(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
) -> Result<StorageMountStatus, String> {
    state.storage_mount.unmount().await;
    let status = state.storage_mount.status().await;
    let _ = app.emit("storage-status-changed", status.clone());
    Ok(status)
}

#[tauri::command]
async fn open_phone_storage(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
) -> Result<(), String> {
    open_phone_storage_inner(&state, &app).await
}

#[tauri::command]
async fn get_vfs_cache_stats(state: State<'_, Arc<AppState>>) -> Result<VfsCacheStats, String> {
    let cache = state.storage_mount.cache();
    tokio::task::spawn_blocking(move || cache.stats())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_vfs_cache(state: State<'_, Arc<AppState>>) -> Result<VfsCacheStats, String> {
    Ok(state.storage_mount.cache().clear_all().await)
}

async fn open_phone_storage_inner(state: &Arc<AppState>, app: &AppHandle) -> Result<(), String> {
    let status = state.storage_mount.status().await;
    if !status.mounted {
        let phone = state
            .connected_phone
            .lock()
            .await
            .clone()
            .ok_or_else(|| "Chưa có điện thoại nào đang kết nối".to_string())?;
        if !status.available_on_phone {
            return Err(status
                .last_error
                .unwrap_or_else(|| "Hãy bật Chia sẻ bộ nhớ và cấp quyền All Files Access trên điện thoại".into()));
        }
        let mounted = state
            .storage_mount
            .mount(&phone.device_name, status.read_only)
            .await?;
        let _ = app.emit("storage-status-changed", mounted);
    }
    state.storage_mount.open_in_file_manager().await
}

#[tauri::command]
async fn start_qr_pairing(state: State<'_, Arc<AppState>>) -> Result<QrPairingResponse, String> {
    let payload = state
        .pairing
        .start_qr_pairing(DEFAULT_QR_TTL_SECS, state.control_port)
        .await
        .map_err(|e| e.to_string())?;

    let json = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let code = QrCode::new(json.as_bytes()).map_err(|e| e.to_string())?;
    let svg_markup = code
        .render::<svg::Color>()
        .min_dimensions(200, 200)
        .dark_color(svg::Color("#0f172a"))
        .light_color(svg::Color("#ffffff"))
        .build();

    Ok(QrPairingResponse {
        payload,
        svg: svg_markup,
    })
}

#[tauri::command]
async fn cancel_qr_pairing(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.pairing.cancel_qr_pairing().await;
    Ok(())
}

#[tauri::command]
async fn respond_pin_pairing(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    approved: bool,
) -> Result<(), String> {
    let pending = state.pending_pin.lock().await.take();
    if let Some(req) = pending {
        let _ = req.responder.send(approved);
        let _ = app.emit("trusted-devices-changed", ());
    }
    Ok(())
}

#[tauri::command]
async fn unpair_device(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    device_id: String,
) -> Result<bool, String> {
    let removed = state
        .pairing
        .unpair(&device_id)
        .await
        .map_err(|e| e.to_string())?;
    if removed {
        let _ = app.emit("trusted-devices-changed", ());
    }
    Ok(removed)
}

#[tauri::command]
async fn update_settings(
    state: State<'_, Arc<AppState>>,
    device_name: String,
    download_dir: String,
    allow_oneshot_commands: bool,
    autostart_enabled: bool,
    auto_mount_storage: Option<bool>,
) -> Result<(), String> {
    let mut cfg = state.config.write().await;
    if !device_name.trim().is_empty() {
        cfg.device_name = device_name.trim().to_string();
    }
    if !download_dir.trim().is_empty() {
        cfg.download_dir = PathBuf::from(download_dir.trim());
    }
    cfg.allow_oneshot_commands = allow_oneshot_commands;
    if let Some(auto_mount) = auto_mount_storage {
        cfg.auto_mount_storage = auto_mount;
    }
    set_autostart_enabled(autostart_enabled)?;
    state.store.save(&cfg).map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
fn linux_autostart_desktop_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart").join("phone-connect.desktop"))
}

fn is_autostart_enabled() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_autostart_desktop_file()
            .map(|p| p.exists())
            .unwrap_or(false)
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "PhoneConnect",
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let path = linux_autostart_desktop_file()
            .ok_or_else(|| "Cannot locate ~/.config/autostart".to_string())?;
        if enabled {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let content = format!(
                "[Desktop Entry]\nType=Application\nName=Phone Connect\nExec=\"{}\"\nTerminal=false\nX-KDE-autostart-after=panel\n",
                exe.display()
            );
            std::fs::write(&path, content).map_err(|e| e.to_string())?;
        } else if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let status = std::process::Command::new("reg")
                .args([
                    "add",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "PhoneConnect",
                    "/t",
                    "REG_SZ",
                    "/d",
                    &format!("\"{}\"", exe.display()),
                    "/f",
                ])
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("Failed to add Windows autostart registry key".into());
            }
        } else {
            let _ = std::process::Command::new("reg")
                .args([
                    "delete",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                    "/v",
                    "PhoneConnect",
                    "/f",
                ])
                .status();
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[tauri::command]
async fn send_clipboard_to_phone(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    send_clipboard_inner(&state).await
}

async fn send_clipboard_inner(state: &Arc<AppState>) -> Result<String, String> {
    let text = state
        .clipboard
        .get_text()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Clipboard máy tính đang trống".to_string())?;

    let device_id = state.config.read().await.device_id.clone();
    let sync = state
        .clipboard_guard
        .prepare_manual_send(&device_id, &text)
        .await
        .map_err(|e| e.to_string())?;

    let tx = state
        .outbound_tx
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Máy chủ chưa sẵn sàng".to_string())?;

    if tx.receiver_count() == 0 {
        return Err("Chưa có điện thoại nào đang kết nối".to_string());
    }

    let env = Envelope {
        id: now_ms(),
        timestamp_ms: now_ms(),
        payload: Some(envelope::Payload::ClipboardSync(sync)),
    };
    let _ = tx.send(env);
    Ok(format!("Đã gửi {} ký tự sang điện thoại", text.chars().count()))
}

#[tauri::command]
async fn get_phone_telemetry(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<PhoneTelemetryDto>, String> {
    Ok(state.phone_telemetry.lock().await.clone())
}

#[tauri::command]
async fn ring_phone(state: State<'_, Arc<AppState>>, enable_flash: bool) -> Result<(), String> {
    send_find_phone(&state, FindPhoneCommand::Start, enable_flash).await
}

#[tauri::command]
async fn stop_ring_phone(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    send_find_phone(&state, FindPhoneCommand::Stop, false).await
}

#[tauri::command]
async fn list_notifications(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<NotificationDto>, String> {
    Ok(state.notifications.lock().await.clone())
}

#[tauri::command]
async fn reply_notification(
    state: State<'_, Arc<AppState>>,
    reply_id: String,
    notification_key: String,
    reply_text: String,
) -> Result<(), String> {
    let text = reply_text.trim().to_string();
    if text.is_empty() || reply_id.is_empty() {
        return Err("Nội dung trả lời không hợp lệ".into());
    }
    let tx = state
        .outbound_tx
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Máy chủ chưa sẵn sàng".to_string())?;
    if tx.receiver_count() == 0 {
        return Err("Chưa có điện thoại nào đang kết nối".into());
    }

    let env = Envelope {
        id: now_ms(),
        timestamp_ms: now_ms(),
        payload: Some(envelope::Payload::NotificationReplyRequest(
            NotificationReplyRequest {
                reply_id,
                notification_key,
                reply_text: text,
            },
        )),
    };
    let _ = tx.send(env);
    Ok(())
}

#[tauri::command]
async fn dismiss_notification(
    state: State<'_, Arc<AppState>>,
    app: AppHandle,
    notification_key: String,
) -> Result<(), String> {
    {
        let mut list = state.notifications.lock().await;
        list.retain(|n| n.notification_key != notification_key);
    }
    if let Some(bridge) = state.notif_bridge.lock().await.clone() {
        bridge.close_by_key(&notification_key).await;
    }

    let local_id = state.config.read().await.device_id.clone();
    if let Some(tx) = state.outbound_tx.lock().await.clone() {
        let env = Envelope {
            id: now_ms(),
            timestamp_ms: now_ms(),
            payload: Some(envelope::Payload::NotificationDismiss(
                NotificationDismiss {
                    notification_key: notification_key.clone(),
                    origin_device_id: local_id,
                },
            )),
        };
        let _ = tx.send(env);
    }
    let _ = app.emit("notifications-changed", ());
    Ok(())
}

#[tauri::command]
async fn list_blocked_notification_apps(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<String>, String> {
    Ok(state.config.read().await.blocked_notification_apps.clone())
}

#[tauri::command]
async fn toggle_blocked_notification_app(
    state: State<'_, Arc<AppState>>,
    app_id: String,
    blocked: bool,
) -> Result<Vec<String>, String> {
    let trimmed = app_id.trim().to_string();
    if trimmed.is_empty() {
        return Err("App ID không hợp lệ".into());
    }
    let mut cfg = state.config.write().await;
    cfg.blocked_notification_apps
        .retain(|a| !a.eq_ignore_ascii_case(&trimmed));
    if blocked {
        cfg.blocked_notification_apps.push(trimmed);
    }
    state.store.save(&cfg).map_err(|e| e.to_string())?;
    Ok(cfg.blocked_notification_apps.clone())
}

#[tauri::command]
async fn send_test_notification_to_phone(
    state: State<'_, Arc<AppState>>,
    title: String,
    text: String,
) -> Result<(), String> {
    let tx = state
        .outbound_tx
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Máy chủ chưa sẵn sàng".to_string())?;
    if tx.receiver_count() == 0 {
        return Err("Chưa có điện thoại nào đang kết nối".into());
    }
    let (local_id, host_name) = {
        let cfg = state.config.read().await;
        (cfg.device_id.clone(), cfg.device_name.clone())
    };
    let hash = phone_connect_os::notifications::NotificationDeduplicator::compute_content_hash(
        &title, &text,
    );
    let env = Envelope {
        id: now_ms(),
        timestamp_ms: now_ms(),
        payload: Some(envelope::Payload::NotificationEvent(NotificationEvent {
            notification_key: format!("pc:manual:{}", now_ms()),
            app_package: "pc.desktop".into(),
            app_name: host_name,
            title,
            text,
            content_sha256: hash,
            origin_device_id: local_id,
            posted_at_ms: now_ms(),
            reply_id: String::new(),
            reply_placeholder: String::new(),
            dismissible: true,
        })),
    };
    let _ = tx.send(env);
    Ok(())
}

async fn send_find_phone(
    state: &Arc<AppState>,
    command: FindPhoneCommand,
    enable_flash: bool,
) -> Result<(), String> {
    let tx = state
        .outbound_tx
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Máy chủ chưa sẵn sàng".to_string())?;

    if tx.receiver_count() == 0 {
        return Err("Chưa có điện thoại nào đang kết nối".to_string());
    }

    let env = Envelope {
        id: now_ms(),
        timestamp_ms: now_ms(),
        payload: Some(envelope::Payload::FindPhoneRequest(FindPhoneRequest {
            command: command as i32,
            enable_flash,
        })),
    };
    let _ = tx.send(env);
    Ok(())
}

fn send_desktop_alert_notification(title: &str, body: &str) {
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .args(["-a", "Phone Connect", title, body])
            .spawn();
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (title, body);
    }
}

#[tauri::command]
async fn list_preset_commands(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<PresetCommandConfig>, String> {
    Ok(state.config.read().await.preset_commands.clone())
}

#[tauri::command]
async fn add_preset_command(
    state: State<'_, Arc<AppState>>,
    command_id: String,
    name: String,
    description: String,
    program: String,
    args: Vec<String>,
    require_confirm: bool,
) -> Result<Vec<PresetCommandConfig>, String> {
    let id = command_id.trim().to_string();
    let prog = program.trim().to_string();
    if id.is_empty() || prog.is_empty() {
        return Err("command_id and program cannot be empty".into());
    }

    let mut cfg = state.config.write().await;
    cfg.preset_commands.retain(|p| p.command_id != id);
    cfg.preset_commands.push(PresetCommandConfig {
        command_id: id,
        name: if name.trim().is_empty() {
            prog.clone()
        } else {
            name.trim().to_string()
        },
        description: description.trim().to_string(),
        icon: "terminal".to_string(),
        program: prog,
        args,
        require_confirm,
    });
    state.store.save(&cfg).map_err(|e| e.to_string())?;
    Ok(cfg.preset_commands.clone())
}

#[tauri::command]
async fn delete_preset_command(
    state: State<'_, Arc<AppState>>,
    command_id: String,
) -> Result<Vec<PresetCommandConfig>, String> {
    let mut cfg = state.config.write().await;
    cfg.preset_commands.retain(|p| p.command_id != command_id);
    state.store.save(&cfg).map_err(|e| e.to_string())?;
    Ok(cfg.preset_commands.clone())
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
    if let Some(state) = app.try_state::<Arc<AppState>>() {
        state.window_visible.store(true, Ordering::Relaxed);
        let st = Arc::clone(state.inner());
        tauri::async_runtime::spawn(async move {
            push_desktop_subscription(&st).await;
        });
    }
}

async fn push_desktop_subscription(state: &Arc<AppState>) {
    let visible = state.window_visible.load(Ordering::Relaxed);
    if let Some(tx) = state.outbound_tx.lock().await.clone() {
        let env = Envelope {
            id: now_ms(),
            timestamp_ms: now_ms(),
            payload: Some(envelope::Payload::FeatureSubscription(FeatureSubscription {
                media_live: false,
                pc_telemetry_live: false,
                phone_telemetry_live: visible,
                input_active: false,
            })),
        };
        let _ = tx.send(env);
    }
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "show", "Mở Phone Connect", true, None::<&str>)?;
    let connect_item =
        MenuItem::with_id(app, "connect_now", "Kết nối ngay (Gửi tín hiệu tới ĐT)", true, None::<&str>)?;
    let open_storage_item =
        MenuItem::with_id(app, "open_storage", "Mở bộ nhớ điện thoại (Dolphin / Explorer)", true, None::<&str>)?;
    let send_clip_item =
        MenuItem::with_id(app, "send_clipboard", "Gửi Clipboard sang điện thoại", true, None::<&str>)?;
    let find_phone_item =
        MenuItem::with_id(app, "find_phone", "Tìm điện thoại (Đổ chuông)", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Thoát", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &connect_item,
            &open_storage_item,
            &send_clip_item,
            &find_phone_item,
            &quit_item,
        ],
    )?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("Phone Connect")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main_window(app),
            "connect_now" => {
                let state = Arc::clone(app.state::<Arc<AppState>>().inner());
                tauri::async_runtime::spawn(async move {
                    match send_connect_signal_inner(&state, true).await {
                        Ok(msg) => info!("{msg}"),
                        Err(e) => error!(error = %e, "Tray connect_now failed"),
                    }
                });
            }
            "open_storage" => {
                let state = Arc::clone(app.state::<Arc<AppState>>().inner());
                let app_h = app.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = open_phone_storage_inner(&state, &app_h).await {
                        error!(error = %e, "Tray open_storage failed");
                        send_desktop_alert_notification("Bộ nhớ điện thoại", &e);
                    }
                });
            }
            "send_clipboard" => {
                let state = Arc::clone(app.state::<Arc<AppState>>().inner());
                tauri::async_runtime::spawn(async move {
                    match send_clipboard_inner(&state).await {
                        Ok(msg) => info!("{msg}"),
                        Err(e) => error!(error = %e, "Manual tray clipboard send failed"),
                    }
                });
            }
            "find_phone" => {
                let state = Arc::clone(app.state::<Arc<AppState>>().inner());
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = send_find_phone(&state, FindPhoneCommand::Start, true).await {
                        error!(error = %e, "Tray find_phone failed");
                    }
                });
            }
            "quit" => {
                let state = Arc::clone(app.state::<Arc<AppState>>().inner());
                let app_h = app.clone();
                tauri::async_runtime::spawn(async move {
                    state.storage_mount.unmount().await;
                    app_h.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}

fn bootstrap_services(app_handle: AppHandle) -> Result<Arc<AppState>, Box<dyn std::error::Error>> {
    let store = ConfigStore::default_location();
    let cfg = store.load_or_create()?;
    let identity = DeviceIdentity::load_or_generate(&store, &cfg.device_id, &cfg.device_name)?;

    let control_port = cfg.control_port;
    let data_port = cfg.data_port;
    let udp_port = cfg.discovery_udp_port;
    let device_id = cfg.device_id.clone();
    let device_name = cfg.device_name.clone();

    let config = Arc::new(RwLock::new(cfg));
    let (pin_tx, mut pin_rx) = mpsc::channel::<PendingPinApproval>(8);
    let pairing = Arc::new(PairingManager::new(
        Arc::clone(&config),
        store.clone(),
        identity.clone(),
        Some(pin_tx),
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let (input_backend, clipboard_backend, media_backend, command_backend) =
        create_platform_backends(Arc::clone(&config), store.clone());
    let clipboard_guard = Arc::new(ClipboardGuard::new());
    let vfs_client = Arc::new(VfsClient::new());
    let vfs_cache = Arc::new(VfsCache::default_location());
    let storage_mount = Arc::new(StorageMountManager::new(
        Arc::clone(&vfs_client),
        Arc::clone(&vfs_cache),
    ));

    // Prune VFS temp cache files older than 3 days on startup and periodically every 6 hours
    {
        let cache_for_pruner = Arc::clone(&vfs_cache);
        let mut rx_prune = shutdown_rx.clone();
        tauri::async_runtime::spawn(async move {
            let c0 = Arc::clone(&cache_for_pruner);
            let _ = tokio::task::spawn_blocking(move || c0.prune_expired()).await;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(6 * 3600));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            loop {
                tokio::select! {
                    changed = rx_prune.changed() => {
                        if changed.is_err() || *rx_prune.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let c = Arc::clone(&cache_for_pruner);
                        let _ = tokio::task::spawn_blocking(move || c.prune_expired()).await;
                    }
                }
            }
        });
    }

    let state = Arc::new(AppState {
        config,
        store,
        identity: identity.clone(),
        pairing: Arc::clone(&pairing),
        clipboard: Arc::clone(&clipboard_backend),
        clipboard_guard: Arc::clone(&clipboard_guard),
        discovery: Mutex::new(None),
        vfs_client: Arc::clone(&vfs_client),
        storage_mount: Arc::clone(&storage_mount),
        connected_phone: Mutex::new(None),
        outbound_tx: Mutex::new(None),
        notif_bridge: Mutex::new(None),
        notifications: Mutex::new(Vec::new()),
        phone_telemetry: Mutex::new(None),
        window_visible: AtomicBool::new(true),
        control_port,
        server_running: true,
        pending_pin: Mutex::new(None),
        _shutdown_tx: shutdown_tx,
    });

    // Forward incoming PIN SAS approval requests to the frontend banner & reveal window
    let state_for_pin = Arc::clone(&state);
    let app_for_pin = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(pending) = pin_rx.recv().await {
            let evt = PinApprovalEvent {
                device_id: pending.device_id.clone(),
                device_name: pending.device_name.clone(),
                cert_fingerprint_sha256: pending.cert_fingerprint_sha256.clone(),
                sas_pin: pending.sas_pin.clone(),
            };
            {
                let mut guard = state_for_pin.pending_pin.lock().await;
                if let Some(old) = guard.take() {
                    let _ = old.responder.send(false);
                }
                *guard = Some(pending);
            }
            show_main_window(&app_for_pin);
            let _ = app_for_pin.emit("pin-approval-requested", evt);
        }
    });

    let file_transfer = Arc::new(FileTransferManager::new(
        Arc::clone(&state.config),
        data_port,
    ));
    let control_handler = Arc::new(DesktopControlHandler::with_vfs(
        Arc::clone(&state.config),
        Arc::clone(&input_backend),
        Arc::clone(&clipboard_backend),
        Arc::clone(&clipboard_guard),
        Arc::clone(&media_backend),
        command_backend,
        Arc::clone(&file_transfer),
        Arc::clone(&vfs_client),
    ));

    let mut ui_events_rx = control_handler.subscribe_ui_events();
    let state_for_ui_events = Arc::clone(&state);
    let app_for_ui_events = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        let mut alert_tracker = BatteryAlertTracker::default();
        while let Ok(evt) = ui_events_rx.recv().await {
            match evt {
                DesktopUiEvent::PhoneConnected {
                    device_id,
                    device_name,
                    peer_ip,
                } => {
                    let info = ConnectedPhoneDto {
                        device_id,
                        device_name,
                        peer_ip,
                    };
                    *state_for_ui_events.connected_phone.lock().await = Some(info.clone());
                    let _ = app_for_ui_events.emit("connection-status-changed", Some(info));
                    let _ = app_for_ui_events.emit("trusted-devices-changed", ());
                }
                DesktopUiEvent::PhoneDisconnected { .. } => {
                    *state_for_ui_events.connected_phone.lock().await = None;
                    *state_for_ui_events.phone_telemetry.lock().await = None;
                    state_for_ui_events.storage_mount.reset_on_disconnect().await;
                    let storage_st = state_for_ui_events.storage_mount.status().await;
                    let _ = app_for_ui_events.emit("connection-status-changed", Option::<ConnectedPhoneDto>::None);
                    let _ = app_for_ui_events.emit("storage-status-changed", storage_st);
                }
                DesktopUiEvent::StorageStatusUpdated(status) => {
                    state_for_ui_events
                        .storage_mount
                        .update_phone_storage_status(&status)
                        .await;
                    let auto_mount = state_for_ui_events.config.read().await.auto_mount_storage;
                    if status.available && auto_mount {
                        let phone_name = state_for_ui_events
                            .connected_phone
                            .lock()
                            .await
                            .as_ref()
                            .map(|p| p.device_name.clone())
                            .unwrap_or_else(|| "Android".to_string());
                        if let Err(e) = state_for_ui_events
                            .storage_mount
                            .mount(&phone_name, status.read_only)
                            .await
                        {
                            error!(error = %e, "Auto-mount phone storage failed");
                        }
                    } else if !status.available {
                        state_for_ui_events.storage_mount.unmount().await;
                    }
                    let storage_st = state_for_ui_events.storage_mount.status().await;
                    let _ = app_for_ui_events.emit("storage-status-changed", storage_st);
                }
                DesktopUiEvent::PhoneTelemetry(tel) => {
                    if let Some(alert) = alert_tracker.evaluate(&tel) {
                        match alert {
                            BatteryAlert::Low(pct) => {
                                send_desktop_alert_notification(
                                    "Điện thoại sắp hết pin",
                                    &format!("Pin điện thoại còn {pct}%. Hãy cắm sạc!"),
                                );
                            }
                            BatteryAlert::Full => {
                                send_desktop_alert_notification(
                                    "Điện thoại đã sạc đầy",
                                    "Pin điện thoại đã đạt 100%.",
                                );
                            }
                        }
                    }
                    let dto = PhoneTelemetryDto::from(tel);
                    *state_for_ui_events.phone_telemetry.lock().await = Some(dto.clone());
                    let _ = app_for_ui_events.emit("phone-telemetry-updated", dto);
                }
                DesktopUiEvent::FindPhoneStatus { ringing } => {
                    let _ = app_for_ui_events.emit("find-phone-status", ringing);
                }
                DesktopUiEvent::NotificationReceived(notif) => {
                    if let Some(bridge) = state_for_ui_events.notif_bridge.lock().await.clone() {
                        bridge.show_phone_notification(&notif).await;
                    }
                    let dto = NotificationDto::from(&notif);
                    {
                        let mut list = state_for_ui_events.notifications.lock().await;
                        list.retain(|n| n.notification_key != dto.notification_key);
                        list.insert(0, dto);
                        if list.len() > 50 {
                            list.truncate(50);
                        }
                    }
                    let _ = app_for_ui_events.emit("notifications-changed", ());
                }
                DesktopUiEvent::NotificationDismissed(dismiss) => {
                    if let Some(bridge) = state_for_ui_events.notif_bridge.lock().await.clone() {
                        bridge.close_by_key(&dismiss.notification_key).await;
                    }
                    {
                        let mut list = state_for_ui_events.notifications.lock().await;
                        list.retain(|n| n.notification_key != dismiss.notification_key);
                    }
                    let _ = app_for_ui_events.emit("notifications-changed", ());
                }
                DesktopUiEvent::NotificationReplyResult(res) => {
                    let _ = app_for_ui_events.emit(
                        "notification-reply-result",
                        NotificationReplyResultDto {
                            reply_id: res.reply_id,
                            success: res.success,
                            error_message: res.error_message,
                        },
                    );
                }
                DesktopUiEvent::ClientSubscriptionUpdated => {
                    // Sync Desktop's current window visibility back to the newly active Android client
                    push_desktop_subscription(&state_for_ui_events).await;
                }
            }
        }
    });

    let subscriptions = control_handler.subscriptions();

    // Start TLS 1.3 ControlServer & On-Demand Media/Telemetry watchers & Notification bridge & DataServer
    let bind_addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, control_port));
    let pairing_for_srv = Arc::clone(&pairing);
    let state_for_srv = Arc::clone(&state);
    let app_for_notif_cb = app_handle.clone();
    let local_dev_id_for_bridge = device_id.clone();
    let shutdown_rx_ctrl = shutdown_rx.clone();
    let shutdown_rx_media = shutdown_rx.clone();
    let shutdown_rx_tel = shutdown_rx.clone();
    let shutdown_rx_notif = shutdown_rx.clone();
    let shutdown_rx_input_reaper = shutdown_rx.clone();
    tauri::async_runtime::spawn(async move {
        match ControlServer::bind(bind_addr, pairing_for_srv, control_handler).await {
            Ok(server) => {
                let outbound_tx = server.outbound_sender();
                *state_for_srv.outbound_tx.lock().await = Some(outbound_tx.clone());
                state_for_srv
                    .vfs_client
                    .set_outbound(Some(outbound_tx.clone()))
                    .await;

                // Periodically close the Wayland RemoteDesktop portal session if idle > 60s
                // or if all Android clients disconnected.
                let input_for_reaper = Arc::clone(&input_backend);
                let tx_for_reaper = outbound_tx.clone();
                let mut rx_reaper = shutdown_rx_input_reaper;
                tauri::async_runtime::spawn(async move {
                    let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
                    loop {
                        tokio::select! {
                            changed = rx_reaper.changed() => {
                                if changed.is_err() || *rx_reaper.borrow() {
                                    let _ = input_for_reaper.release_session().await;
                                    break;
                                }
                            }
                            _ = interval.tick() => {
                                if tx_for_reaper.receiver_count() == 0 {
                                    let _ = input_for_reaper.release_session().await;
                                } else {
                                    let _ = input_for_reaper
                                        .release_if_idle(std::time::Duration::from_secs(60))
                                        .await;
                                }
                            }
                        }
                    }
                });

                let state_for_dismiss = Arc::clone(&state_for_srv);
                let app_for_dismiss = app_for_notif_cb.clone();
                let bridge = DesktopNotificationBridge::new(
                    local_dev_id_for_bridge,
                    outbound_tx.clone(),
                    Arc::new(move |key: String| {
                        let st = Arc::clone(&state_for_dismiss);
                        let app_h = app_for_dismiss.clone();
                        tauri::async_runtime::spawn(async move {
                            st.notifications
                                .lock()
                                .await
                                .retain(|n| n.notification_key != key);
                            let _ = app_h.emit("notifications-changed", ());
                        });
                    }),
                );
                bridge.start_listeners(shutdown_rx_notif);
                *state_for_srv.notif_bridge.lock().await = Some(bridge);

                spawn_media_watcher(
                    media_backend,
                    Arc::clone(&subscriptions),
                    outbound_tx.clone(),
                    shutdown_rx_media,
                );
                spawn_telemetry_watcher(subscriptions, outbound_tx, shutdown_rx_tel);
                if let Err(e) = server.run(shutdown_rx_ctrl).await {
                    error!(error = %e, "ControlServer exited with error");
                }
            }
            Err(e) => {
                error!(error = %e, addr = %bind_addr, "Failed to bind ControlServer");
            }
        }
    });

    let data_bind_addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, data_port));
    let pairing_for_data = Arc::clone(&pairing);
    tauri::async_runtime::spawn(async move {
        match DataServer::bind(data_bind_addr, pairing_for_data, file_transfer).await {
            Ok(server) => {
                if let Err(e) = server.run(shutdown_rx).await {
                    error!(error = %e, "DataServer exited with error");
                }
            }
            Err(e) => {
                error!(error = %e, addr = %data_bind_addr, "Failed to bind DataServer");
            }
        }
    });

    let fp = identity.fingerprint_sha256.clone();
    let state_for_disc = Arc::clone(&state);
    let mut shutdown_rx_disc = state._shutdown_tx.subscribe();
    tauri::async_runtime::spawn(async move {
        let info = LocalDiscoveryInfo {
            device_id,
            device_name,
            platform: current_platform_label().to_string(),
            control_port,
            data_port,
            cert_fingerprint_sha256: fp,
            udp_port,
        };
        match DiscoveryService::start(info, true).await {
            Ok(service) => {
                let service = Arc::new(service);
                *state_for_disc.discovery.lock().await = Some(Arc::clone(&service));
                info!("DiscoveryService started (mDNS + PC-initiated ConnectSignal)");

                // Initial ConnectSignal burst on startup to wake paired phones immediately
                let _ = send_connect_signal_inner(&state_for_disc, false).await;

                // Lightweight background beacon every 12s ONLY while disconnected & paired phones exist.
                // Stops automatically (0 traffic) as soon as a phone connects!
                let mut beacon_interval = tokio::time::interval(std::time::Duration::from_secs(12));
                beacon_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                beacon_interval.tick().await; // consume immediate first tick
                loop {
                    tokio::select! {
                        changed = shutdown_rx_disc.changed() => {
                            if changed.is_err() || *shutdown_rx_disc.borrow() {
                                break;
                            }
                        }
                        _ = beacon_interval.tick() => {
                            let is_connected = state_for_disc.connected_phone.lock().await.is_some();
                            if !is_connected {
                                let _ = send_connect_signal_inner(&state_for_disc, false).await;
                            }
                        }
                    }
                }
            }
            Err(e) => {
                error!(error = %e, "Failed to start DiscoveryService");
            }
        }
    });

    Ok(state)
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    tauri::Builder::default()
        .setup(|app| {
            let state = bootstrap_services(app.handle().clone())?;
            app.manage(state);
            setup_tray(app.handle())?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Keep daemon & TLS connection alive in System Tray; tell Android to stop periodic phone telemetry.
                let _ = window.hide();
                api.prevent_close();
                if let Some(state) = window.app_handle().try_state::<Arc<AppState>>() {
                    state.window_visible.store(false, Ordering::Relaxed);
                    let st = Arc::clone(state.inner());
                    tauri::async_runtime::spawn(async move {
                        push_desktop_subscription(&st).await;
                    });
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            send_connect_signal,
            get_storage_status,
            mount_phone_storage,
            unmount_phone_storage,
            open_phone_storage,
            get_vfs_cache_stats,
            clear_vfs_cache,
            start_qr_pairing,
            cancel_qr_pairing,
            respond_pin_pairing,
            unpair_device,
            update_settings,
            send_clipboard_to_phone,
            get_phone_telemetry,
            ring_phone,
            stop_ring_phone,
            list_notifications,
            reply_notification,
            dismiss_notification,
            list_blocked_notification_apps,
            toggle_blocked_notification_app,
            send_test_notification_to_phone,
            list_preset_commands,
            add_preset_command,
            delete_preset_command,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Phone Connect desktop app");
}
