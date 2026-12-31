use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreResult;
use crate::{DEFAULT_CONTROL_PORT, DEFAULT_DATA_PORT, DEFAULT_DISCOVERY_UDP_PORT};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrustedDevice {
    pub device_id: String,
    pub device_name: String,
    pub cert_fingerprint_sha256: String,
    pub paired_at_ms: u64,
    #[serde(default)]
    pub last_known_ip: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetCommandConfig {
    pub command_id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub program: String,
    pub args: Vec<String>,
    pub require_confirm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub control_port: u16,
    pub data_port: u16,
    pub discovery_udp_port: u16,
    pub download_dir: PathBuf,
    /// Opt-in toggle for arbitrary one-shot remote commands (disabled by default).
    pub allow_oneshot_commands: bool,
    pub oneshot_timeout_secs: u32,
    /// Saved xdg-desktop-portal RemoteDesktop restore token (Linux Wayland).
    pub wayland_restore_token: Option<String>,
    /// App packages or names muted from Phone <-> PC notification sync.
    #[serde(default)]
    pub blocked_notification_apps: Vec<String>,
    /// Automatically mount phone storage as a virtual drive (Dolphin FUSE / Windows WebDAV) on connect.
    #[serde(default = "default_true")]
    pub auto_mount_storage: bool,
    pub trusted_devices: Vec<TrustedDevice>,
    pub preset_commands: Vec<PresetCommandConfig>,
}

fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            device_id: Uuid::new_v4().to_string(),
            device_name: detect_hostname(),
            control_port: DEFAULT_CONTROL_PORT,
            data_port: DEFAULT_DATA_PORT,
            discovery_udp_port: DEFAULT_DISCOVERY_UDP_PORT,
            download_dir: default_download_dir(),
            allow_oneshot_commands: false,
            oneshot_timeout_secs: 30,
            wayland_restore_token: None,
            blocked_notification_apps: Vec::new(),
            auto_mount_storage: true,
            trusted_devices: Vec::new(),
            preset_commands: default_presets(),
        }
    }
}

impl AppConfig {
    pub fn is_trusted_fingerprint(&self, fingerprint_hex: &str) -> bool {
        self.trusted_devices
            .iter()
            .any(|d| d.cert_fingerprint_sha256.eq_ignore_ascii_case(fingerprint_hex))
    }

    pub fn find_trusted_by_fingerprint(&self, fingerprint_hex: &str) -> Option<&TrustedDevice> {
        self.trusted_devices
            .iter()
            .find(|d| d.cert_fingerprint_sha256.eq_ignore_ascii_case(fingerprint_hex))
    }

    pub fn upsert_trusted_device(&mut self, device: TrustedDevice) {
        if let Some(existing) = self
            .trusted_devices
            .iter_mut()
            .find(|d| d.device_id == device.device_id || d.cert_fingerprint_sha256.eq_ignore_ascii_case(&device.cert_fingerprint_sha256))
        {
            *existing = device;
        } else {
            self.trusted_devices.push(device);
        }
    }

    pub fn remove_trusted_device(&mut self, device_id: &str) -> bool {
        let before = self.trusted_devices.len();
        self.trusted_devices.retain(|d| d.device_id != device_id);
        self.trusted_devices.len() != before
    }

    /// Updates `last_known_ip` for a trusted device if it changed. Returns `true` if modified.
    pub fn update_trusted_last_ip(&mut self, fingerprint_hex: &str, ip: &str) -> bool {
        if let Some(dev) = self
            .trusted_devices
            .iter_mut()
            .find(|d| d.cert_fingerprint_sha256.eq_ignore_ascii_case(fingerprint_hex))
        {
            if dev.last_known_ip.as_deref() != Some(ip) {
                dev.last_known_ip = Some(ip.to_string());
                return true;
            }
        }
        false
    }

    /// Collects all unique last-known LAN IPs of paired devices for directed UDP wake signals.
    pub fn trusted_last_ips(&self) -> Vec<std::net::IpAddr> {
        let mut ips = Vec::new();
        for dev in &self.trusted_devices {
            if let Some(raw) = &dev.last_known_ip {
                if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
                    if !ip.is_loopback() && !ip.is_unspecified() && !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
        }
        ips
    }
}

/// Persistent config directory manager (`config.json`, `cert.pem`, `key.pem`).
#[derive(Debug, Clone)]
pub struct ConfigStore {
    dir: PathBuf,
}

impl ConfigStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn default_location() -> Self {
        let dir = ProjectDirs::from("com", "phoneconnect", "PhoneConnect")
            .map(|p| p.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".phone-connect"));
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    pub fn cert_path(&self) -> PathBuf {
        self.dir.join("cert.pem")
    }

    pub fn key_path(&self) -> PathBuf {
        self.dir.join("key.pem")
    }

    pub fn load_or_create(&self) -> CoreResult<AppConfig> {
        std::fs::create_dir_all(&self.dir)?;
        let path = self.config_path();
        if path.exists() {
            let content = std::fs::read_to_string(&path)?;
            let config: AppConfig = serde_json::from_str(&content)?;
            Ok(config)
        } else {
            let config = AppConfig::default();
            self.save(&config)?;
            Ok(config)
        }
    }

    pub fn save(&self, config: &AppConfig) -> CoreResult<()> {
        std::fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_string_pretty(config)?;
        let tmp_path = self.dir.join("config.json.tmp");
        std::fs::write(&tmp_path, json)?;
        std::fs::rename(&tmp_path, self.config_path())?;
        Ok(())
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn detect_hostname() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .or_else(|_| std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Desktop".to_string())
}

fn default_download_dir() -> PathBuf {
    UserDirs::new()
        .and_then(|u| u.download_dir().map(|d| d.join("PhoneConnect")))
        .unwrap_or_else(|| PathBuf::from("Downloads/PhoneConnect"))
}

fn default_presets() -> Vec<PresetCommandConfig> {
    #[cfg(target_os = "linux")]
    {
        vec![
            PresetCommandConfig {
                command_id: "lock_screen".into(),
                name: "Khóa màn hình".into(),
                description: "Khóa phiên đăng nhập KDE/Linux".into(),
                icon: "lock".into(),
                program: "loginctl".into(),
                args: vec!["lock-session".into()],
                require_confirm: false,
            },
            PresetCommandConfig {
                command_id: "suspend".into(),
                name: "Chế độ ngủ".into(),
                description: "Đưa máy tính vào trạng thái ngủ (Suspend)".into(),
                icon: "moon".into(),
                program: "systemctl".into(),
                args: vec!["suspend".into()],
                require_confirm: true,
            },
        ]
    }
    #[cfg(target_os = "windows")]
    {
        vec![
            PresetCommandConfig {
                command_id: "lock_screen".into(),
                name: "Khóa màn hình".into(),
                description: "Khóa phiên đăng nhập Windows".into(),
                icon: "lock".into(),
                program: "rundll32.exe".into(),
                args: vec!["user32.dll,LockWorkStation".into()],
                require_confirm: false,
            },
            PresetCommandConfig {
                command_id: "suspend".into(),
                name: "Chế độ ngủ".into(),
                description: "Đưa máy tính vào trạng thái ngủ".into(),
                icon: "moon".into(),
                program: "rundll32.exe".into(),
                args: vec!["powrprof.dll,SetSuspendState".into(), "0,1,0".into()],
                require_confirm: true,
            },
        ]
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Vec::new()
    }
}
