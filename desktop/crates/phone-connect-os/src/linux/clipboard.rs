use async_trait::async_trait;
use phone_connect_core::error::{CoreError, CoreResult};
use phone_connect_core::os::ClipboardBackend;
use tokio::process::Command;
use tokio::sync::Mutex;
use tracing::debug;
use zbus::{Connection, Proxy};

const KLIPPER_SERVICE: &str = "org.kde.klipper";
const KLIPPER_PATH: &str = "/klipper";
const KLIPPER_IFACE: &str = "org.kde.klipper.klipper";

/// Fedora KDE (Wayland) `ClipboardBackend` using KDE Klipper over D-Bus,
/// with `wl-paste` / `wl-copy` fallback if Klipper is unavailable.
pub struct LinuxClipboardBackend {
    conn: Mutex<Option<Connection>>,
}

impl Default for LinuxClipboardBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxClipboardBackend {
    pub fn new() -> Self {
        Self {
            conn: Mutex::new(None),
        }
    }

    async fn session_bus(&self) -> CoreResult<Connection> {
        let mut guard = self.conn.lock().await;
        if let Some(conn) = guard.as_ref() {
            return Ok(conn.clone());
        }
        let conn = Connection::session()
            .await
            .map_err(|e| CoreError::OsBackend(format!("D-Bus session failed: {e}")))?;
        *guard = Some(conn.clone());
        Ok(conn)
    }

    async fn klipper_get(&self) -> CoreResult<String> {
        let conn = self.session_bus().await?;
        let proxy = Proxy::new(&conn, KLIPPER_SERVICE, KLIPPER_PATH, KLIPPER_IFACE)
            .await
            .map_err(|e| CoreError::OsBackend(format!("Klipper proxy failed: {e}")))?;
        let text: String = proxy
            .call("getClipboardContents", &())
            .await
            .map_err(|e| CoreError::OsBackend(format!("Klipper getClipboardContents failed: {e}")))?;
        Ok(text)
    }

    async fn klipper_set(&self, text: &str) -> CoreResult<()> {
        let conn = self.session_bus().await?;
        let proxy = Proxy::new(&conn, KLIPPER_SERVICE, KLIPPER_PATH, KLIPPER_IFACE)
            .await
            .map_err(|e| CoreError::OsBackend(format!("Klipper proxy failed: {e}")))?;
        proxy
            .call_noreply("setClipboardContents", &(text,))
            .await
            .map_err(|e| CoreError::OsBackend(format!("Klipper setClipboardContents failed: {e}")))?;
        Ok(())
    }
}

#[async_trait]
impl ClipboardBackend for LinuxClipboardBackend {
    async fn get_text(&self) -> CoreResult<Option<String>> {
        match self.klipper_get().await {
            Ok(text) => {
                if text.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(text))
                }
            }
            Err(e) => {
                debug!(error = %e, "Klipper unavailable, falling back to wl-paste");
                let out = Command::new("wl-paste")
                    .args(["--no-newline", "--type", "text/plain;charset=utf-8"])
                    .output()
                    .await
                    .map_err(|err| CoreError::OsBackend(format!("wl-paste failed: {err}")))?;
                if !out.status.success() {
                    return Ok(None);
                }
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                if text.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(text))
                }
            }
        }
    }

    async fn set_text(&self, text: &str) -> CoreResult<()> {
        match self.klipper_set(text).await {
            Ok(()) => Ok(()),
            Err(e) => {
                debug!(error = %e, "Klipper unavailable, falling back to wl-copy");
                use tokio::io::AsyncWriteExt;
                let mut child = Command::new("wl-copy")
                    .arg("--type")
                    .arg("text/plain;charset=utf-8")
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .map_err(|err| CoreError::OsBackend(format!("wl-copy failed: {err}")))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(text.as_bytes()).await?;
                }
                let _ = child.wait().await?;
                Ok(())
            }
        }
    }
}
