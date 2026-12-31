use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use phone_connect_core::proto::VfsErrorCode;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tracing::{debug, info};

use crate::vfs::{VfsClient, VFS_MAX_CHUNK_BYTES};

/// Files up to 50 MB are hydrated into the 3-day local SSD cache on first open.
/// Larger files (e.g., 4K videos) and bulk Copy/Cut operations stream directly via RAM read-ahead.
pub const MAX_DISK_CACHE_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// Local temp cache retention period: 3 days since last access.
pub const CACHE_TTL: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// In-memory read-ahead window (2 MB) for streaming large files and Copy/Cut without duplicating on SSD.
const STREAM_READAHEAD_BYTES: usize = 2 * 1024 * 1024;
const MAX_STREAM_ENTRIES: usize = 8;

#[derive(Debug, Clone, Serialize)]
pub struct VfsCacheStats {
    pub file_count: usize,
    pub total_bytes: u64,
    pub cache_dir: String,
}

struct StreamWindow {
    file_key: String,
    offset: u64,
    data: Vec<u8>,
}

/// Hybrid VFS read cache:
/// - Small/medium files (<= 50 MB) opened normally hydrate once (in 1 MB chunks) into a local
///   temp directory (`~/.cache/phone-connect/vfs-cache/`) and auto-expire 3 days after last access.
/// - Large files (> 50 MB) and bulk Copy/Cut operations bypass disk cache and use a 2 MB RAM
///   read-ahead buffer for full-speed sequential streaming without duplicating data on disk.
pub struct VfsCache {
    cache_dir: PathBuf,
    /// Per-file hydration locks so concurrent reads on the same file don't double-download.
    hydrate_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Small LRU ring of 2 MB RAM read-ahead buffers for streaming large files & Copy/Cut.
    stream_windows: Mutex<Vec<StreamWindow>>,
}

impl VfsCache {
    pub fn default_location() -> Self {
        let dir = default_cache_dir();
        Self::new(dir)
    }

    pub fn new(cache_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&cache_dir);
        Self {
            cache_dir,
            hydrate_locks: Mutex::new(HashMap::new()),
            stream_windows: Mutex::new(Vec::new()),
        }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn file_key(device_id: &str, path: &str, size_bytes: u64, modified_ms: u64) -> String {
        let mut hasher = Sha256::new();
        hasher.update(device_id.as_bytes());
        hasher.update(b"|");
        hasher.update(path.as_bytes());
        hasher.update(b"|");
        hasher.update(size_bytes.to_le_bytes());
        hasher.update(b"|");
        hasher.update(modified_ms.to_le_bytes());
        hex::encode(hasher.finalize())
    }

    fn cached_file_path(&self, key: &str) -> PathBuf {
        self.cache_dir.join(format!("{key}.bin"))
    }

    /// Reads `[offset, offset + length)` using the hybrid caching strategy.
    #[allow(clippy::too_many_arguments)]
    pub async fn read_range(
        &self,
        vfs: &VfsClient,
        device_id: &str,
        path: &str,
        size_bytes: u64,
        modified_ms: u64,
        offset: u64,
        length: u32,
        bypass_disk_cache: bool,
    ) -> Result<Vec<u8>, VfsErrorCode> {
        if offset >= size_bytes || length == 0 {
            return Ok(Vec::new());
        }

        let key = Self::file_key(device_id, path, size_bytes, modified_ms);
        let cache_path = self.cached_file_path(&key);

        // Even if bypass_disk_cache is true (e.g., Copy/Cut), if the file is ALREADY
        // hydrated on local SSD, serving from SSD is instant and saves Wi-Fi bandwidth!
        if let Some(bytes) = try_read_cached_slice(&cache_path, size_bytes, offset, length) {
            return Ok(bytes);
        }

        // Case A: Small/medium file (<= 50 MB) opened normally -> hydrate once into 3-day SSD cache
        if !bypass_disk_cache && size_bytes <= MAX_DISK_CACHE_FILE_BYTES {
            self.hydrate_to_disk(vfs, path, size_bytes, &key, &cache_path)
                .await?;
            if let Some(bytes) = try_read_cached_slice(&cache_path, size_bytes, offset, length) {
                return Ok(bytes);
            }
            // Fallback to direct read if disk write failed unexpectedly
            return vfs.read(path, offset, length).await;
        }

        // Case B: Large file (> 50 MB) or bulk Copy/Cut -> 2 MB RAM read-ahead streaming
        self.read_streaming(vfs, path, size_bytes, &key, offset, length)
            .await
    }

    async fn hydrate_to_disk(
        &self,
        vfs: &VfsClient,
        path: &str,
        size_bytes: u64,
        key: &str,
        cache_path: &Path,
    ) -> Result<(), VfsErrorCode> {
        let lock = {
            let mut map = self.hydrate_locks.lock().await;
            Arc::clone(
                map.entry(key.to_string())
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        let _guard = lock.lock().await;

        // Re-check after acquiring lock in case another reader just finished hydrating it
        if is_valid_cached_file(cache_path, size_bytes) {
            return Ok(());
        }

        let _ = fs::create_dir_all(&self.cache_dir);
        let tmp_path = self.cache_dir.join(format!("{key}.tmp"));
        let mut tmp_file = match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)
        {
            Ok(f) => f,
            Err(_) => return Ok(()), // Non-fatal: caller will fall back to direct read
        };

        let mut cursor = 0u64;
        while cursor < size_bytes {
            let want = (size_bytes - cursor).min(VFS_MAX_CHUNK_BYTES as u64) as u32;
            match vfs.read(path, cursor, want).await {
                Ok(chunk) => {
                    if chunk.is_empty() {
                        break;
                    }
                    if tmp_file.write_all(&chunk).is_err() {
                        let _ = fs::remove_file(&tmp_path);
                        return Ok(());
                    }
                    cursor += chunk.len() as u64;
                }
                Err(code) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(code);
                }
            }
        }

        let _ = tmp_file.flush();
        drop(tmp_file);
        if cursor == size_bytes {
            let _ = fs::rename(&tmp_path, cache_path);
            debug!(path, size_bytes, "Hydrated file into 3-day VFS temp cache");
        } else {
            let _ = fs::remove_file(&tmp_path);
        }
        Ok(())
    }

    async fn read_streaming(
        &self,
        vfs: &VfsClient,
        path: &str,
        size_bytes: u64,
        key: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, VfsErrorCode> {
        let want_end = (offset + length as u64).min(size_bytes);
        let want_len = (want_end - offset) as usize;

        // 1. Check 2 MB RAM read-ahead buffer first
        {
            let windows = self.stream_windows.lock().await;
            if let Some(win) = windows.iter().find(|w| {
                w.file_key == key
                    && offset >= w.offset
                    && want_end <= w.offset + w.data.len() as u64
            }) {
                let start = (offset - win.offset) as usize;
                return Ok(win.data[start..start + want_len].to_vec());
            }
        }

        // 2. Fetch a 2 MB read-ahead window starting at `offset` (or larger if caller requested more)
        let fetch_len = want_len
            .max(STREAM_READAHEAD_BYTES)
            .min((size_bytes - offset) as usize) as u32;
        let fetched = vfs.read(path, offset, fetch_len).await?;
        let slice_len = fetched.len().min(want_len);
        let result = fetched[..slice_len].to_vec();

        if !fetched.is_empty() {
            let mut windows = self.stream_windows.lock().await;
            windows.retain(|w| w.file_key != key);
            if windows.len() >= MAX_STREAM_ENTRIES {
                windows.remove(0);
            }
            windows.push(StreamWindow {
                file_key: key.to_string(),
                offset,
                data: fetched,
            });
        }

        Ok(result)
    }

    /// Invalidates any RAM stream window (called on write/truncate/delete/rename).
    pub async fn invalidate_stream(&self) {
        self.stream_windows.lock().await.clear();
    }

    /// Deletes cached files whose last-access (`mtime`) is older than `CACHE_TTL` (3 days).
    pub fn prune_expired(&self) -> usize {
        self.prune_expired_with_ttl(CACHE_TTL)
    }

    pub fn prune_expired_with_ttl(&self, ttl: Duration) -> usize {
        let Ok(entries) = fs::read_dir(&self.cache_dir) else {
            return 0;
        };
        let now = SystemTime::now();
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let expired = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mt| now.duration_since(mt).ok())
                .map(|age| age >= ttl)
                .unwrap_or(false);
            if expired && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            info!(removed, "Pruned expired VFS temp cache files (> 3 days)");
        }
        removed
    }

    pub fn stats(&self) -> VfsCacheStats {
        let mut file_count = 0usize;
        let mut total_bytes = 0u64;
        if let Ok(entries) = fs::read_dir(&self.cache_dir) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        file_count += 1;
                        total_bytes = total_bytes.saturating_add(meta.len());
                    }
                }
            }
        }
        VfsCacheStats {
            file_count,
            total_bytes,
            cache_dir: self.cache_dir.display().to_string(),
        }
    }

    pub async fn clear_all(&self) -> VfsCacheStats {
        self.stream_windows.lock().await.clear();
        self.hydrate_locks.lock().await.clear();
        if let Ok(entries) = fs::read_dir(&self.cache_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let _ = fs::remove_file(p);
                }
            }
        }
        self.stats()
    }
}

fn is_valid_cached_file(path: &Path, expected_size: u64) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.len() == expected_size)
        .unwrap_or(false)
}

fn try_read_cached_slice(
    cache_path: &Path,
    expected_size: u64,
    offset: u64,
    length: u32,
) -> Option<Vec<u8>> {
    if !is_valid_cached_file(cache_path, expected_size) {
        return None;
    }
    let mut file = File::open(cache_path).ok()?;
    // Refresh mtime so 3-day TTL counts from last access
    let _ = file.set_modified(SystemTime::now());
    file.seek(SeekFrom::Start(offset)).ok()?;
    let to_read = (expected_size - offset).min(length as u64) as usize;
    let mut buf = vec![0u8; to_read];
    let mut filled = 0;
    while filled < to_read {
        let n = file.read(&mut buf[filled..]).ok()?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Some(buf)
}

fn default_cache_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
            return PathBuf::from(xdg).join("phone-connect").join("vfs-cache");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".cache")
                .join("phone-connect")
                .join("vfs-cache");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("PhoneConnect").join("vfs-cache");
        }
    }
    std::env::temp_dir().join("phone-connect-vfs-cache")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use phone_connect_core::proto::{
        envelope, vfs_request, vfs_response, Envelope, VfsReadResponse, VfsResponse,
    };
    use tokio::sync::broadcast;

    #[tokio::test]
    async fn hybrid_cache_hydrates_small_file_once_and_prunes_by_ttl() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "phone-connect-vfs-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let cache = VfsCache::new(tmp_dir.clone());

        let vfs = Arc::new(VfsClient::new());
        let (tx, mut rx) = broadcast::channel::<Envelope>(16);
        vfs.set_outbound(Some(tx)).await;

        let rpc_count = Arc::new(AtomicUsize::new(0));
        let payload = b"0123456789abcdefghijklmnopqrstuvwxyz".to_vec();

        let vfs_bg = Arc::clone(&vfs);
        let rpc_bg = Arc::clone(&rpc_count);
        let payload_bg = payload.clone();
        let responder = tokio::spawn(async move {
            while let Ok(env) = rx.recv().await {
                if let Some(envelope::Payload::VfsRequest(req)) = env.payload {
                    if let Some(vfs_request::Op::Read(r)) = req.op {
                        rpc_bg.fetch_add(1, Ordering::Relaxed);
                        let start = (r.offset as usize).min(payload_bg.len());
                        let end = (start + r.length as usize).min(payload_bg.len());
                        vfs_bg
                            .complete_response(VfsResponse {
                                request_id: req.request_id,
                                error: VfsErrorCode::VfsErrorNone as i32,
                                error_message: String::new(),
                                result: Some(vfs_response::Result::Read(VfsReadResponse {
                                    data: payload_bg[start..end].to_vec(),
                                    eof: end >= payload_bg.len(),
                                })),
                            })
                            .await;
                    }
                }
            }
        });

        // First read hydrates full file into 3-day disk cache (1 RPC)
        let first = cache
            .read_range(&vfs, "phone-1", "DCIM/a.jpg", payload.len() as u64, 1000, 0, 10, false)
            .await
            .unwrap();
        assert_eq!(first, b"0123456789");
        assert_eq!(rpc_count.load(Ordering::Relaxed), 1);

        // Second read (different offset) hits local SSD cache -> 0 additional RPCs!
        let second = cache
            .read_range(&vfs, "phone-1", "DCIM/a.jpg", payload.len() as u64, 1000, 10, 10, false)
            .await
            .unwrap();
        assert_eq!(second, b"abcdefghij");
        assert_eq!(rpc_count.load(Ordering::Relaxed), 1);

        assert_eq!(cache.stats().file_count, 1);

        // Pruning with 3-day TTL keeps fresh file; pruning with 0s TTL removes it
        assert_eq!(cache.prune_expired_with_ttl(CACHE_TTL), 0);
        assert_eq!(cache.prune_expired_with_ttl(Duration::from_secs(0)), 1);
        assert_eq!(cache.stats().file_count, 0);

        responder.abort();
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
