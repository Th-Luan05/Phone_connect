use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use phone_connect_core::config::now_ms;
use phone_connect_core::proto::{
    envelope, vfs_request, vfs_response, Envelope, StorageStatusUpdate, VfsCreateRequest,
    VfsDeleteRequest, VfsEntry, VfsErrorCode, VfsListDirRequest, VfsMkdirRequest, VfsReadRequest,
    VfsRenameRequest, VfsRequest, VfsResponse, VfsStatFsRequest, VfsStatRequest,
    VfsTruncateRequest, VfsWriteRequest,
};
use serde::Serialize;
use tokio::sync::{broadcast, oneshot, Mutex, RwLock};
use tracing::{debug, info, warn};

const VFS_RPC_TIMEOUT: Duration = Duration::from_secs(15);
pub const VFS_MAX_CHUNK_BYTES: usize = 1024 * 1024; // 1 MB per RPC chunk

#[derive(Debug, Clone, Serialize)]
pub struct StorageRootDto {
    pub name: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StorageMountStatus {
    pub mounted: bool,
    pub mount_point: Option<String>,
    pub device_name: Option<String>,
    pub read_only: bool,
    pub available_on_phone: bool,
    pub permission_granted_on_phone: bool,
    pub roots: Vec<StorageRootDto>,
    pub last_error: Option<String>,
}

/// Async RPC multiplexer that sends `VfsRequest` frames over the active TLS 1.3 Control Channel
/// and matches incoming `VfsResponse` frames by `request_id`.
pub struct VfsClient {
    outbound_tx: RwLock<Option<broadcast::Sender<Envelope>>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<VfsResponse>>>,
    next_req_id: AtomicU64,
    next_env_id: AtomicU64,
}

impl Default for VfsClient {
    fn default() -> Self {
        Self::new()
    }
}

impl VfsClient {
    pub fn new() -> Self {
        Self {
            outbound_tx: RwLock::new(None),
            pending: Mutex::new(HashMap::new()),
            next_req_id: AtomicU64::new(1),
            next_env_id: AtomicU64::new(900_000),
        }
    }

    pub async fn set_outbound(&self, tx: Option<broadcast::Sender<Envelope>>) {
        *self.outbound_tx.write().await = tx;
    }

    pub async fn complete_response(&self, resp: VfsResponse) {
        let sender = self.pending.lock().await.remove(&resp.request_id);
        if let Some(tx) = sender {
            let _ = tx.send(resp);
        }
    }

    /// Aborts all in-flight RPCs immediately (called when the phone disconnects) so FUSE/WebDAV
    /// never stalls Dolphin or File Explorer waiting for a dead socket.
    pub async fn cancel_all_pending(&self) {
        let mut map = self.pending.lock().await;
        for (req_id, tx) in map.drain() {
            let _ = tx.send(VfsResponse {
                request_id: req_id,
                error: VfsErrorCode::VfsErrorIo as i32,
                error_message: "Phone disconnected".into(),
                result: None,
            });
        }
    }

    async fn call(&self, op: vfs_request::Op) -> Result<VfsResponse, VfsErrorCode> {
        let tx = {
            let guard = self.outbound_tx.read().await;
            guard.clone()
        }
        .ok_or(VfsErrorCode::VfsErrorIo)?;

        if tx.receiver_count() == 0 {
            return Err(VfsErrorCode::VfsErrorIo);
        }

        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (resp_tx, resp_rx) = oneshot::channel();
        self.pending.lock().await.insert(req_id, resp_tx);

        let env = Envelope {
            id: self.next_env_id.fetch_add(1, Ordering::Relaxed),
            timestamp_ms: now_ms(),
            payload: Some(envelope::Payload::VfsRequest(VfsRequest {
                request_id: req_id,
                op: Some(op),
            })),
        };

        if tx.send(env).is_err() {
            self.pending.lock().await.remove(&req_id);
            return Err(VfsErrorCode::VfsErrorIo);
        }

        let resp = match tokio::time::timeout(VFS_RPC_TIMEOUT, resp_rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) | Err(_) => {
                self.pending.lock().await.remove(&req_id);
                debug!(req_id, "VFS RPC timed out or dropped");
                return Err(VfsErrorCode::VfsErrorIo);
            }
        };

        let code = VfsErrorCode::try_from(resp.error).unwrap_or(VfsErrorCode::VfsErrorIo);
        if code != VfsErrorCode::VfsErrorNone {
            return Err(code);
        }
        Ok(resp)
    }

    pub async fn stat(&self, path: &str) -> Result<VfsEntry, VfsErrorCode> {
        let resp = self
            .call(vfs_request::Op::Stat(VfsStatRequest {
                path: path.to_string(),
            }))
            .await?;
        match resp.result {
            Some(vfs_response::Result::Stat(s)) => s.entry.ok_or(VfsErrorCode::VfsErrorIo),
            _ => Err(VfsErrorCode::VfsErrorIo),
        }
    }

    pub async fn list_dir(&self, path: &str) -> Result<Vec<VfsEntry>, VfsErrorCode> {
        let resp = self
            .call(vfs_request::Op::ListDir(VfsListDirRequest {
                path: path.to_string(),
            }))
            .await?;
        match resp.result {
            Some(vfs_response::Result::ListDir(l)) => Ok(l.entries),
            _ => Err(VfsErrorCode::VfsErrorIo),
        }
    }

    pub async fn read(&self, path: &str, offset: u64, length: u32) -> Result<Vec<u8>, VfsErrorCode> {
        let mut out = Vec::new();
        let mut cursor = offset;
        let mut remaining = length as usize;

        while remaining > 0 {
            let chunk = remaining.min(VFS_MAX_CHUNK_BYTES) as u32;
            let resp = self
                .call(vfs_request::Op::Read(VfsReadRequest {
                    path: path.to_string(),
                    offset: cursor,
                    length: chunk,
                }))
                .await?;
            match resp.result {
                Some(vfs_response::Result::Read(r)) => {
                    let got = r.data.len();
                    out.extend_from_slice(&r.data);
                    cursor += got as u64;
                    remaining = remaining.saturating_sub(got);
                    if r.eof || got == 0 {
                        break;
                    }
                }
                _ => return Err(VfsErrorCode::VfsErrorIo),
            }
        }
        Ok(out)
    }

    pub async fn write(
        &self,
        path: &str,
        offset: u64,
        data: &[u8],
        create_if_missing: bool,
        truncate: bool,
    ) -> Result<u32, VfsErrorCode> {
        if data.is_empty() {
            let resp = self
                .call(vfs_request::Op::Write(VfsWriteRequest {
                    path: path.to_string(),
                    offset,
                    data: Vec::new(),
                    create_if_missing,
                    truncate,
                }))
                .await?;
            return match resp.result {
                Some(vfs_response::Result::Write(w)) => Ok(w.bytes_written),
                _ => Ok(0),
            };
        }

        let mut total_written = 0u32;
        let mut cursor = offset;
        let mut is_first = true;
        for chunk in data.chunks(VFS_MAX_CHUNK_BYTES) {
            let resp = self
                .call(vfs_request::Op::Write(VfsWriteRequest {
                    path: path.to_string(),
                    offset: cursor,
                    data: chunk.to_vec(),
                    create_if_missing: create_if_missing && is_first,
                    truncate: truncate && is_first,
                }))
                .await?;
            is_first = false;
            match resp.result {
                Some(vfs_response::Result::Write(w)) => {
                    total_written = total_written.saturating_add(w.bytes_written);
                    cursor += w.bytes_written as u64;
                }
                _ => return Err(VfsErrorCode::VfsErrorIo),
            }
        }
        Ok(total_written)
    }

    pub async fn create(&self, path: &str) -> Result<VfsEntry, VfsErrorCode> {
        let resp = self
            .call(vfs_request::Op::Create(VfsCreateRequest {
                path: path.to_string(),
            }))
            .await?;
        match resp.result {
            Some(vfs_response::Result::Stat(s)) => s.entry.ok_or(VfsErrorCode::VfsErrorIo),
            _ => Err(VfsErrorCode::VfsErrorIo),
        }
    }

    pub async fn truncate(&self, path: &str, size_bytes: u64) -> Result<(), VfsErrorCode> {
        let _ = self
            .call(vfs_request::Op::Truncate(VfsTruncateRequest {
                path: path.to_string(),
                size_bytes,
            }))
            .await?;
        Ok(())
    }

    pub async fn mkdir(&self, path: &str) -> Result<VfsEntry, VfsErrorCode> {
        let resp = self
            .call(vfs_request::Op::Mkdir(VfsMkdirRequest {
                path: path.to_string(),
            }))
            .await?;
        match resp.result {
            Some(vfs_response::Result::Stat(s)) => s.entry.ok_or(VfsErrorCode::VfsErrorIo),
            _ => Err(VfsErrorCode::VfsErrorIo),
        }
    }

    pub async fn rename(&self, from_path: &str, to_path: &str) -> Result<(), VfsErrorCode> {
        let _ = self
            .call(vfs_request::Op::Rename(VfsRenameRequest {
                from_path: from_path.to_string(),
                to_path: to_path.to_string(),
            }))
            .await?;
        Ok(())
    }

    pub async fn delete(&self, path: &str, recursive: bool) -> Result<(), VfsErrorCode> {
        let _ = self
            .call(vfs_request::Op::Delete(VfsDeleteRequest {
                path: path.to_string(),
                recursive,
            }))
            .await?;
        Ok(())
    }

    pub async fn stat_fs(&self, path: &str) -> Result<(u64, u64), VfsErrorCode> {
        let resp = self
            .call(vfs_request::Op::StatFs(VfsStatFsRequest {
                path: path.to_string(),
            }))
            .await?;
        match resp.result {
            Some(vfs_response::Result::StatFs(s)) => Ok((s.total_bytes, s.available_bytes)),
            _ => Err(VfsErrorCode::VfsErrorIo),
        }
    }
}

#[cfg(target_os = "linux")]
type PlatformMountHandle = crate::linux::storage_fuse::FuseMountHandle;

#[cfg(target_os = "windows")]
type PlatformMountHandle = crate::windows::storage_webdav::WebDavMountHandle;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
struct PlatformMountHandle;

use crate::vfs_cache::VfsCache;

/// Manages the lifecycle of the virtual drive mount (Linux FUSE + Dolphin Places, or
/// Windows 11 local WebDAV bridge).
pub struct StorageMountManager {
    vfs: Arc<VfsClient>,
    cache: Arc<VfsCache>,
    inner: Mutex<MountInner>,
}

struct MountInner {
    active: Option<PlatformMountHandle>,
    status: StorageMountStatus,
}

impl StorageMountManager {
    pub fn new(vfs: Arc<VfsClient>, cache: Arc<VfsCache>) -> Self {
        Self {
            vfs,
            cache,
            inner: Mutex::new(MountInner {
                active: None,
                status: StorageMountStatus::default(),
            }),
        }
    }

    pub fn cache(&self) -> Arc<VfsCache> {
        Arc::clone(&self.cache)
    }

    pub async fn update_phone_storage_status(&self, update: &StorageStatusUpdate) {
        let mut inner = self.inner.lock().await;
        inner.status.available_on_phone = update.available;
        inner.status.permission_granted_on_phone = update.permission_granted;
        inner.status.read_only = update.read_only;
        inner.status.roots = update
            .roots
            .iter()
            .map(|r| StorageRootDto {
                name: r.name.clone(),
                total_bytes: r.total_bytes,
                available_bytes: r.available_bytes,
            })
            .collect();
        if !update.available {
            inner.status.last_error = if !update.permission_granted {
                Some("Điện thoại chưa cấp quyền All Files Access".into())
            } else {
                Some("Chia sẻ bộ nhớ đang tắt trên điện thoại".into())
            };
        } else {
            inner.status.last_error = None;
        }
    }

    pub async fn status(&self) -> StorageMountStatus {
        self.inner.lock().await.status.clone()
    }

    pub async fn mount(&self, device_name: &str, read_only: bool) -> Result<StorageMountStatus, String> {
        // Unmount any existing mount first so mode changes (RW <-> RO) or device switches apply cleanly
        self.unmount().await;

        let rt_handle = tokio::runtime::Handle::current();
        #[cfg(target_os = "linux")]
        let res = crate::linux::storage_fuse::mount_phone_fuse(
            Arc::clone(&self.vfs),
            Arc::clone(&self.cache),
            rt_handle,
            device_name,
            read_only,
        );

        #[cfg(target_os = "windows")]
        let res = crate::windows::storage_webdav::mount_phone_webdav(
            Arc::clone(&self.vfs),
            Arc::clone(&self.cache),
            rt_handle,
            device_name,
            read_only,
        )
        .await;

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let res: Result<(PlatformMountHandle, String), String> = {
            let _ = (rt_handle, device_name, read_only);
            Err("Storage mount not supported on this OS".into())
        };

        let mut inner = self.inner.lock().await;
        match res {
            Ok((handle, mount_point)) => {
                info!(device = %device_name, mount_point = %mount_point, read_only, "Mounted phone storage virtual drive");
                inner.active = Some(handle);
                inner.status.mounted = true;
                inner.status.mount_point = Some(mount_point);
                inner.status.device_name = Some(device_name.to_string());
                inner.status.read_only = read_only;
                inner.status.last_error = None;
                Ok(inner.status.clone())
            }
            Err(err) => {
                warn!(error = %err, "Failed to mount phone storage");
                inner.status.mounted = false;
                inner.status.mount_point = None;
                inner.status.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub async fn unmount(&self) {
        let handle = {
            let mut inner = self.inner.lock().await;
            inner.status.mounted = false;
            inner.status.mount_point = None;
            inner.active.take()
        };
        if let Some(h) = handle {
            #[cfg(target_os = "linux")]
            {
                let _ = tokio::task::spawn_blocking(move || h.unmount()).await;
            }
            #[cfg(target_os = "windows")]
            {
                h.unmount().await;
            }
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            {
                drop(h);
            }
            info!("Unmounted phone storage virtual drive");
        }
    }

    pub async fn reset_on_disconnect(&self) {
        self.vfs.cancel_all_pending().await;
        self.unmount().await;
        let mut inner = self.inner.lock().await;
        inner.status = StorageMountStatus::default();
    }

    pub async fn open_in_file_manager(&self) -> Result<(), String> {
        let mount_point = self
            .inner
            .lock()
            .await
            .status
            .mount_point
            .clone()
            .ok_or_else(|| "Bộ nhớ điện thoại chưa được gắn".to_string())?;

        #[cfg(target_os = "linux")]
        {
            // Prefer Dolphin on Fedora KDE, fall back to xdg-open
            if std::process::Command::new("dolphin")
                .arg(&mount_point)
                .spawn()
                .is_err()
            {
                std::process::Command::new("xdg-open")
                    .arg(&mount_point)
                    .spawn()
                    .map_err(|e| format!("Không thể mở trình quản lý tệp: {e}"))?;
            }
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            std::process::Command::new("explorer.exe")
                .arg(&mount_point)
                .spawn()
                .map_err(|e| format!("Không thể mở File Explorer: {e}"))?;
            Ok(())
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = mount_point;
            Err("Không hỗ trợ mở trình quản lý tệp trên HĐH này".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phone_connect_core::proto::{VfsReadResponse, VfsStatResponse};

    #[tokio::test]
    async fn vfs_client_roundtrip_and_disconnect_cancel() {
        let client = Arc::new(VfsClient::new());
        let (tx, mut rx) = broadcast::channel::<Envelope>(16);
        client.set_outbound(Some(tx)).await;

        let client_bg = Arc::clone(&client);
        let responder = tokio::spawn(async move {
            let env = rx.recv().await.unwrap();
            let req = match env.payload {
                Some(envelope::Payload::VfsRequest(r)) => r,
                other => panic!("Expected VfsRequest, got {other:?}"),
            };
            client_bg
                .complete_response(VfsResponse {
                    request_id: req.request_id,
                    error: VfsErrorCode::VfsErrorNone as i32,
                    error_message: String::new(),
                    result: Some(vfs_response::Result::Stat(VfsStatResponse {
                        entry: Some(VfsEntry {
                            name: "photo.jpg".into(),
                            is_dir: false,
                            size_bytes: 1234,
                            modified_ms: 1_700_000_000_000,
                            read_only: false,
                        }),
                    })),
                })
                .await;

            // Second call: read chunk
            let env2 = rx.recv().await.unwrap();
            let req2 = match env2.payload {
                Some(envelope::Payload::VfsRequest(r)) => r,
                other => panic!("Expected VfsRequest, got {other:?}"),
            };
            client_bg
                .complete_response(VfsResponse {
                    request_id: req2.request_id,
                    error: VfsErrorCode::VfsErrorNone as i32,
                    error_message: String::new(),
                    result: Some(vfs_response::Result::Read(VfsReadResponse {
                        data: b"hello-phone".to_vec(),
                        eof: true,
                    })),
                })
                .await;
        });

        let entry = client.stat("DCIM/photo.jpg").await.unwrap();
        assert_eq!(entry.name, "photo.jpg");
        assert_eq!(entry.size_bytes, 1234);

        let bytes = client.read("DCIM/photo.jpg", 0, 64).await.unwrap();
        assert_eq!(bytes, b"hello-phone");
        responder.await.unwrap();

        // Cancel in-flight RPC on disconnect returns VfsErrorIo immediately
        let client_cancel = Arc::clone(&client);
        let pending_call = tokio::spawn(async move { client_cancel.stat("DCIM/hang.jpg").await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        client.cancel_all_pending().await;
        assert_eq!(pending_call.await.unwrap(), Err(VfsErrorCode::VfsErrorIo));
    }
}
