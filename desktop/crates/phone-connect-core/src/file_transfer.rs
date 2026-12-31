use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tokio::fs::{self, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch, RwLock};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tracing::{debug, info, warn};

use crate::config::AppConfig;
use crate::error::{CoreError, CoreResult};
use crate::framing::{read_frame, sanitize_relative_path, write_frame};
use crate::pairing::PairingManager;
use crate::proto::{
    DataStreamHeader, FileCancel, FileComplete, FileOffer, FileOfferAck, FileProgress,
    FileResumeInfo,
};
use crate::security::{cert_fingerprint_sha256, DeviceIdentity};

const CHUNK_SIZE: usize = 64 * 1024; // 64 KB streaming chunks
const PART_DIR_NAME: &str = ".phoneconnect_part";

#[derive(Debug, Clone)]
pub enum FileTransferEvent {
    Progress(FileProgress),
    Completed {
        transfer_id: String,
        file_id: String,
        saved_path: PathBuf,
    },
    Failed {
        transfer_id: String,
        file_id: String,
        error: String,
    },
    Cancelled {
        transfer_id: String,
    },
}

#[derive(Debug, Clone)]
struct ExpectedFile {
    relative_path: PathBuf,
    size_bytes: u64,
    expected_sha256: String,
    part_path: PathBuf,
    completed: bool,
}

#[derive(Debug, Clone)]
struct TransferSession {
    files: HashMap<String, ExpectedFile>,
    cancelled: bool,
}

/// Manages incoming batch/folder file offers, `.part` offset resume state,
/// SHA-256 verification, and safe finalization into `config.download_dir`.
pub struct FileTransferManager {
    config: Arc<RwLock<AppConfig>>,
    data_port: u16,
    sessions: RwLock<HashMap<String, TransferSession>>,
    events_tx: broadcast::Sender<FileTransferEvent>,
}

impl FileTransferManager {
    pub fn new(config: Arc<RwLock<AppConfig>>, data_port: u16) -> Self {
        let (events_tx, _) = broadcast::channel(128);
        Self {
            config,
            data_port,
            sessions: RwLock::new(HashMap::new()),
            events_tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<FileTransferEvent> {
        self.events_tx.subscribe()
    }

    pub fn data_port(&self) -> u16 {
        self.data_port
    }

    /// Processes a `FileOffer` from a trusted peer, validating all relative paths
    /// against Path Traversal and inspecting existing `.part` files to compute
    /// exact byte offsets for resumable transfers.
    pub async fn handle_file_offer(&self, offer: FileOffer) -> CoreResult<FileOfferAck> {
        if offer.transfer_id.trim().is_empty() || offer.files.is_empty() {
            return Ok(FileOfferAck {
                transfer_id: offer.transfer_id,
                accepted: false,
                reject_reason: "Empty transfer_id or file list".into(),
                data_port: self.data_port as u32,
                resume_info: Vec::new(),
            });
        }

        let download_dir = self.config.read().await.download_dir.clone();
        let part_dir = download_dir.join(PART_DIR_NAME);
        fs::create_dir_all(&part_dir).await?;

        let mut expected_map = HashMap::with_capacity(offer.files.len());
        let mut resume_info = Vec::with_capacity(offer.files.len());

        for entry in offer.files {
            if entry.file_id.trim().is_empty() {
                return Ok(FileOfferAck {
                    transfer_id: offer.transfer_id,
                    accepted: false,
                    reject_reason: "File entry missing file_id".into(),
                    data_port: self.data_port as u32,
                    resume_info: Vec::new(),
                });
            }

            let rel_path = match sanitize_relative_path(&entry.relative_path) {
                Ok(p) => p,
                Err(_) => {
                    warn!(path = %entry.relative_path, "Rejected FileOffer due to invalid/traversal path");
                    return Ok(FileOfferAck {
                        transfer_id: offer.transfer_id,
                        accepted: false,
                        reject_reason: format!("Invalid relative path: {}", entry.relative_path),
                        data_port: self.data_port as u32,
                        resume_info: Vec::new(),
                    });
                }
            };

            let part_key = compute_part_key(&offer.transfer_id, &entry.file_id, &entry.sha256);
            let part_path = part_dir.join(format!("{part_key}.part"));

            let mut resume_offset = 0u64;
            let mut already_completed = false;

            if let Ok(meta) = fs::metadata(&part_path).await {
                let len = meta.len();
                if len == entry.size_bytes && entry.size_bytes > 0 {
                    if !entry.sha256.is_empty()
                        && sha256_file(&part_path).await.ok().as_deref()
                            == Some(&entry.sha256.to_ascii_lowercase())
                    {
                        let final_path = finalize_part_file(&part_path, &download_dir, &rel_path).await?;
                        already_completed = true;
                        resume_offset = entry.size_bytes;
                        let _ = self.events_tx.send(FileTransferEvent::Completed {
                            transfer_id: offer.transfer_id.clone(),
                            file_id: entry.file_id.clone(),
                            saved_path: final_path,
                        });
                    } else {
                        let _ = fs::remove_file(&part_path).await;
                    }
                } else if len < entry.size_bytes {
                    resume_offset = len;
                } else {
                    // Oversized/corrupt partial file: reset to 0.
                    let _ = fs::remove_file(&part_path).await;
                }
            }

            resume_info.push(FileResumeInfo {
                file_id: entry.file_id.clone(),
                resume_offset,
                already_completed,
            });

            expected_map.insert(
                entry.file_id,
                ExpectedFile {
                    relative_path: rel_path,
                    size_bytes: entry.size_bytes,
                    expected_sha256: entry.sha256.to_ascii_lowercase(),
                    part_path,
                    completed: already_completed,
                },
            );
        }

        self.sessions.write().await.insert(
            offer.transfer_id.clone(),
            TransferSession {
                files: expected_map,
                cancelled: false,
            },
        );

        Ok(FileOfferAck {
            transfer_id: offer.transfer_id,
            accepted: true,
            reject_reason: String::new(),
            data_port: self.data_port as u32,
            resume_info,
        })
    }

    /// Cancels an active transfer and cleans up its `.part` files.
    pub async fn handle_file_cancel(&self, cancel: FileCancel) {
        let removed = {
            let mut guard = self.sessions.write().await;
            if let Some(session) = guard.get_mut(&cancel.transfer_id) {
                session.cancelled = true;
            }
            guard.remove(&cancel.transfer_id)
        };

        if let Some(session) = removed {
            for (_, file) in session.files {
                if !file.completed {
                    let _ = fs::remove_file(&file.part_path).await;
                }
            }
        }

        let _ = self.events_tx.send(FileTransferEvent::Cancelled {
            transfer_id: cancel.transfer_id,
        });
    }

    async fn is_cancelled(&self, transfer_id: &str) -> bool {
        self.sessions
            .read()
            .await
            .get(transfer_id)
            .map(|s| s.cancelled)
            .unwrap_or(true)
    }

    /// Receives a raw file stream on the Data Channel according to `DataStreamHeader`.
    pub async fn receive_data_stream<S>(&self, mut stream: S) -> CoreResult<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let header: DataStreamHeader = read_frame(&mut stream).await?;
        let expected = {
            let guard = self.sessions.read().await;
            let session = guard.get(&header.transfer_id).ok_or_else(|| {
                CoreError::InvalidPath(format!("Unknown transfer_id: {}", header.transfer_id))
            })?;
            if session.cancelled {
                return Err(CoreError::PolicyDenied("Transfer was cancelled".into()));
            }
            session
                .files
                .get(&header.file_id)
                .cloned()
                .ok_or_else(|| {
                    CoreError::InvalidPath(format!("Unknown file_id: {}", header.file_id))
                })?
        };

        if header.offset.saturating_add(header.length) > expected.size_bytes {
            let resp = FileComplete {
                transfer_id: header.transfer_id,
                file_id: header.file_id,
                verified_ok: false,
                error_message: "Stream range exceeds declared file size".into(),
            };
            let _ = write_frame(&mut stream, &resp).await;
            return Ok(());
        }

        if let Some(parent) = expected.part_path.parent() {
            fs::create_dir_all(parent).await?;
        }

        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&expected.part_path)
            .await?;

        let current_len = file.metadata().await?.len();
        if header.offset > current_len {
            let resp = FileComplete {
                transfer_id: header.transfer_id,
                file_id: header.file_id,
                verified_ok: false,
                error_message: format!(
                    "Invalid resume offset {} > existing length {}",
                    header.offset, current_len
                ),
            };
            let _ = write_frame(&mut stream, &resp).await;
            return Ok(());
        }

        file.seek(SeekFrom::Start(header.offset)).await?;

        let mut remaining = header.length;
        let mut transferred = header.offset;
        let mut buf = vec![0u8; CHUNK_SIZE];

        while remaining > 0 {
            if self.is_cancelled(&header.transfer_id).await {
                drop(file);
                let _ = fs::remove_file(&expected.part_path).await;
                return Ok(());
            }

            let to_read = (remaining as usize).min(buf.len());
            let n = stream.read(&mut buf[..to_read]).await?;
            if n == 0 {
                // Peer disconnected mid-stream; keep `.part` file on disk for resume!
                file.flush().await?;
                debug!(
                    transfer_id = %header.transfer_id,
                    file_id = %header.file_id,
                    saved_bytes = transferred,
                    "Data stream interrupted; preserved .part file for resume"
                );
                return Ok(());
            }

            file.write_all(&buf[..n]).await?;
            remaining -= n as u64;
            transferred += n as u64;

            let _ = self.events_tx.send(FileTransferEvent::Progress(FileProgress {
                transfer_id: header.transfer_id.clone(),
                file_id: header.file_id.clone(),
                bytes_transferred: transferred,
                total_bytes: expected.size_bytes,
            }));
        }

        file.flush().await?;
        drop(file);

        // If we have reached the full file size, verify SHA-256 and finalize!
        let final_len = fs::metadata(&expected.part_path).await?.len();
        if final_len == expected.size_bytes {
            let verified_ok = if expected.expected_sha256.is_empty() {
                true
            } else {
                let actual = sha256_file(&expected.part_path).await?;
                actual == expected.expected_sha256
            };

            if verified_ok {
                let download_dir = self.config.read().await.download_dir.clone();
                let saved_path =
                    finalize_part_file(&expected.part_path, &download_dir, &expected.relative_path)
                        .await?;

                if let Some(session) = self.sessions.write().await.get_mut(&header.transfer_id) {
                    if let Some(entry) = session.files.get_mut(&header.file_id) {
                        entry.completed = true;
                    }
                }

                info!(
                    transfer_id = %header.transfer_id,
                    file_id = %header.file_id,
                    path = %saved_path.display(),
                    "File received and SHA-256 verified"
                );

                let _ = self.events_tx.send(FileTransferEvent::Completed {
                    transfer_id: header.transfer_id.clone(),
                    file_id: header.file_id.clone(),
                    saved_path,
                });

                let resp = FileComplete {
                    transfer_id: header.transfer_id,
                    file_id: header.file_id,
                    verified_ok: true,
                    error_message: String::new(),
                };
                write_frame(&mut stream, &resp).await?;
            } else {
                warn!(
                    transfer_id = %header.transfer_id,
                    file_id = %header.file_id,
                    "File SHA-256 mismatch; removing corrupt .part file"
                );
                let _ = fs::remove_file(&expected.part_path).await;
                let msg = "SHA-256 integrity verification failed".to_string();
                let _ = self.events_tx.send(FileTransferEvent::Failed {
                    transfer_id: header.transfer_id.clone(),
                    file_id: header.file_id.clone(),
                    error: msg.clone(),
                });
                let resp = FileComplete {
                    transfer_id: header.transfer_id,
                    file_id: header.file_id,
                    verified_ok: false,
                    error_message: msg,
                };
                write_frame(&mut stream, &resp).await?;
            }
        }

        Ok(())
    }
}

/// Dedicated TLS 1.3 TCP server for bulk File Transfer streams so large files
/// never cause head-of-line blocking on the Control Channel.
pub struct DataServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    acceptor: TlsAcceptor,
    pairing: Arc<PairingManager>,
    manager: Arc<FileTransferManager>,
}

impl DataServer {
    pub async fn bind(
        bind_addr: SocketAddr,
        pairing: Arc<PairingManager>,
        manager: Arc<FileTransferManager>,
    ) -> CoreResult<Self> {
        let server_cfg = pairing.identity().build_server_config()?;
        let acceptor = TlsAcceptor::from(server_cfg);
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        info!(addr = %local_addr, "DataServer listening (TLS 1.3 File Transfer)");

        Ok(Self {
            listener,
            local_addr,
            acceptor,
            pairing,
            manager,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> CoreResult<()> {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        info!("DataServer shutting down");
                        break;
                    }
                }
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, peer_addr)) => {
                            let acceptor = self.acceptor.clone();
                            let pairing = Arc::clone(&self.pairing);
                            let manager = Arc::clone(&self.manager);

                            tokio::spawn(async move {
                                if let Err(e) = handle_data_connection(
                                    stream,
                                    peer_addr,
                                    acceptor,
                                    pairing,
                                    manager,
                                ).await {
                                    debug!(peer = %peer_addr, error = %e, "Data connection ended");
                                }
                            });
                        }
                        Err(e) => warn!(error = %e, "DataServer accept error"),
                    }
                }
            }
        }
        Ok(())
    }
}

async fn handle_data_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    acceptor: TlsAcceptor,
    pairing: Arc<PairingManager>,
    manager: Arc<FileTransferManager>,
) -> CoreResult<()> {
    let tls_stream = acceptor
        .accept(stream)
        .await
        .map_err(|e| CoreError::Tls(format!("Data TLS handshake failed: {e}")))?;

    let peer_fp = {
        let (_, conn) = tls_stream.get_ref();
        let cert = conn
            .peer_certificates()
            .and_then(|c| c.first())
            .ok_or_else(|| CoreError::Unauthorized("No client certificate on Data Channel".into()))?;
        cert_fingerprint_sha256(cert.as_ref())
    };

    if !pairing.is_trusted(&peer_fp).await {
        warn!(peer = %peer_addr, fp = %peer_fp, "Rejected untrusted peer on Data Channel");
        return Err(CoreError::Unauthorized("Untrusted peer on Data Channel".into()));
    }

    manager.receive_data_stream(tls_stream).await
}

/// Client helper to stream a byte slice (starting at `offset`) to a `DataServer` over TLS 1.3.
/// Returns `Some(FileComplete)` when `wait_complete` is true (i.e., when finishing the file).
pub async fn send_bytes_to_data_server(
    addr: SocketAddr,
    identity: &DeviceIdentity,
    expected_server_fp: String,
    header: DataStreamHeader,
    bytes: &[u8],
    wait_complete: bool,
) -> CoreResult<Option<FileComplete>> {
    let client_cfg = identity.build_client_config(Some(expected_server_fp))?;
    let connector = TlsConnector::from(client_cfg);
    let tcp = TcpStream::connect(addr).await?;
    let server_name = rustls_pki_types::ServerName::try_from("localhost")
        .map_err(|e| CoreError::Tls(e.to_string()))?;
    let mut tls = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| CoreError::Tls(e.to_string()))?;

    write_frame(&mut tls, &header).await?;
    tls.write_all(bytes).await?;
    tls.flush().await?;

    if wait_complete {
        let complete: FileComplete = read_frame(&mut tls).await?;
        Ok(Some(complete))
    } else {
        Ok(None)
    }
}

pub async fn sha256_file(path: &Path) -> CoreResult<String> {
    let mut file = fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn sha256_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn compute_part_key(transfer_id: &str, file_id: &str, sha256: &str) -> String {
    let mut hasher = Sha256::new();
    if !sha256.is_empty() {
        // Key by file_id + expected sha256 so re-offers across reconnects resume cleanly.
        hasher.update(file_id.as_bytes());
        hasher.update(b":");
        hasher.update(sha256.to_ascii_lowercase().as_bytes());
    } else {
        hasher.update(transfer_id.as_bytes());
        hasher.update(b":");
        hasher.update(file_id.as_bytes());
    }
    hex::encode(hasher.finalize())
}

async fn finalize_part_file(
    part_path: &Path,
    download_dir: &Path,
    relative_path: &Path,
) -> CoreResult<PathBuf> {
    let target = download_dir.join(relative_path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).await?;
    }

    let final_path = unique_destination_path(&target).await;
    if let Err(_) = fs::rename(part_path, &final_path).await {
        // Fallback for cross-filesystem moves
        fs::copy(part_path, &final_path).await?;
        let _ = fs::remove_file(part_path).await;
    }
    Ok(final_path)
}

async fn unique_destination_path(target: &Path) -> PathBuf {
    if !fs::try_exists(target).await.unwrap_or(false) {
        return target.to_path_buf();
    }

    let parent = target.parent().unwrap_or_else(|| Path::new(""));
    let stem = target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = target.extension().and_then(|e| e.to_str());

    for idx in 1..10_000u32 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = parent.join(candidate_name);
        if !fs::try_exists(&candidate).await.unwrap_or(false) {
            return candidate;
        }
    }

    target.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    use tempfile::tempdir;

    use crate::config::{now_ms, ConfigStore, TrustedDevice};
    use crate::proto::FileEntry;

    async fn setup_data_harness() -> (
        SocketAddr,
        DeviceIdentity,
        DeviceIdentity,
        Arc<FileTransferManager>,
        PathBuf,
        watch::Sender<bool>,
        tempfile::TempDir,
    ) {
        let dir = tempdir().unwrap();
        let store = ConfigStore::new(dir.path().join("cfg"));
        let download_dir = dir.path().join("downloads");
        let mut cfg = store.load_or_create().unwrap();
        cfg.download_dir = download_dir.clone();

        let host_id = DeviceIdentity::load_or_generate(&store, &cfg.device_id, "Host").unwrap();
        let phone_id = DeviceIdentity::generate("phone-ft", "Android").unwrap();
        cfg.upsert_trusted_device(TrustedDevice {
            device_id: "phone-ft".into(),
            device_name: "Android".into(),
            cert_fingerprint_sha256: phone_id.fingerprint_sha256.clone(),
            paired_at_ms: now_ms(),
            last_known_ip: None,
        });
        store.save(&cfg).unwrap();

        let config = Arc::new(RwLock::new(cfg));
        let pairing = Arc::new(PairingManager::new(
            Arc::clone(&config),
            store,
            host_id.clone(),
            None,
        ));
        let manager = Arc::new(FileTransferManager::new(Arc::clone(&config), 0));
        let server = DataServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Arc::clone(&pairing),
            Arc::clone(&manager),
        )
        .await
        .unwrap();
        let addr = server.local_addr();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        tokio::spawn(async move {
            let _ = server.run(shutdown_rx).await;
        });

        (addr, host_id, phone_id, manager, download_dir, shutdown_tx, dir)
    }

    #[tokio::test]
    async fn batch_folder_transfer_and_sha256_verification() {
        let (addr, host_id, phone_id, manager, download_dir, shutdown_tx, _dir) =
            setup_data_harness().await;

        let file1_bytes = b"Hello from Android nested folder!".to_vec();
        let file2_bytes = vec![0xABu8; 150_000]; // > 2 chunks
        let sha1 = sha256_bytes(&file1_bytes);
        let sha2 = sha256_bytes(&file2_bytes);

        let ack = manager
            .handle_file_offer(FileOffer {
                transfer_id: "tx-batch-1".into(),
                total_bytes: (file1_bytes.len() + file2_bytes.len()) as u64,
                files: vec![
                    FileEntry {
                        file_id: "f1".into(),
                        relative_path: "Trip2026/notes.txt".into(),
                        size_bytes: file1_bytes.len() as u64,
                        sha256: sha1,
                        modified_ms: 0,
                    },
                    FileEntry {
                        file_id: "f2".into(),
                        relative_path: "Trip2026/photos/raw.bin".into(),
                        size_bytes: file2_bytes.len() as u64,
                        sha256: sha2,
                        modified_ms: 0,
                    },
                ],
            })
            .await
            .unwrap();
        assert!(ack.accepted);
        assert_eq!(ack.resume_info.len(), 2);

        let c1 = send_bytes_to_data_server(
            addr,
            &phone_id,
            host_id.fingerprint_sha256.clone(),
            DataStreamHeader {
                transfer_id: "tx-batch-1".into(),
                file_id: "f1".into(),
                offset: 0,
                length: file1_bytes.len() as u64,
            },
            &file1_bytes,
            true,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(c1.verified_ok);

        let c2 = send_bytes_to_data_server(
            addr,
            &phone_id,
            host_id.fingerprint_sha256.clone(),
            DataStreamHeader {
                transfer_id: "tx-batch-1".into(),
                file_id: "f2".into(),
                offset: 0,
                length: file2_bytes.len() as u64,
            },
            &file2_bytes,
            true,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(c2.verified_ok);

        assert_eq!(
            fs::read(download_dir.join("Trip2026/notes.txt")).await.unwrap(),
            file1_bytes
        );
        assert_eq!(
            fs::read(download_dir.join("Trip2026/photos/raw.bin"))
                .await
                .unwrap(),
            file2_bytes
        );

        let _ = shutdown_tx.send(true);
    }

    #[tokio::test]
    async fn interrupted_transfer_resumes_from_exact_offset() {
        let (addr, host_id, phone_id, manager, download_dir, shutdown_tx, _dir) =
            setup_data_harness().await;

        let full_data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let sha = sha256_bytes(&full_data);
        let split_at = 80_000usize;

        // First offer
        let ack1 = manager
            .handle_file_offer(FileOffer {
                transfer_id: "tx-res-1".into(),
                total_bytes: full_data.len() as u64,
                files: vec![FileEntry {
                    file_id: "big-file".into(),
                    relative_path: "video.mp4".into(),
                    size_bytes: full_data.len() as u64,
                    sha256: sha.clone(),
                    modified_ms: 0,
                }],
            })
            .await
            .unwrap();
        assert!(ack1.accepted);
        assert_eq!(ack1.resume_info[0].resume_offset, 0);

        // Send only first 80,000 bytes, then drop connection (simulating Wi-Fi drop)
        send_bytes_to_data_server(
            addr,
            &phone_id,
            host_id.fingerprint_sha256.clone(),
            DataStreamHeader {
                transfer_id: "tx-res-1".into(),
                file_id: "big-file".into(),
                offset: 0,
                length: full_data.len() as u64,
            },
            &full_data[..split_at],
            false,
        )
        .await
        .unwrap();

        // Give server a moment to flush the partial write
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Re-offer with a new transfer_id -> server reports resume_offset == 80,000
        let ack2 = manager
            .handle_file_offer(FileOffer {
                transfer_id: "tx-res-2".into(),
                total_bytes: full_data.len() as u64,
                files: vec![FileEntry {
                    file_id: "big-file".into(),
                    relative_path: "video.mp4".into(),
                    size_bytes: full_data.len() as u64,
                    sha256: sha,
                    modified_ms: 0,
                }],
            })
            .await
            .unwrap();
        assert!(ack2.accepted);
        assert_eq!(ack2.resume_info[0].resume_offset, split_at as u64);
        assert!(!ack2.resume_info[0].already_completed);

        // Send remaining bytes starting from resume_offset
        let complete = send_bytes_to_data_server(
            addr,
            &phone_id,
            host_id.fingerprint_sha256.clone(),
            DataStreamHeader {
                transfer_id: "tx-res-2".into(),
                file_id: "big-file".into(),
                offset: split_at as u64,
                length: (full_data.len() - split_at) as u64,
            },
            &full_data[split_at..],
            true,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(complete.verified_ok);

        assert_eq!(fs::read(download_dir.join("video.mp4")).await.unwrap(), full_data);
        let _ = shutdown_tx.send(true);
    }

    #[tokio::test]
    async fn path_traversal_offer_is_rejected() {
        let (_addr, _host_id, _phone_id, manager, _download_dir, shutdown_tx, _dir) =
            setup_data_harness().await;

        let ack = manager
            .handle_file_offer(FileOffer {
                transfer_id: "tx-evil".into(),
                total_bytes: 10,
                files: vec![FileEntry {
                    file_id: "evil".into(),
                    relative_path: "../../.bashrc".into(),
                    size_bytes: 10,
                    sha256: String::new(),
                    modified_ms: 0,
                }],
            })
            .await
            .unwrap();
        assert!(!ack.accepted);
        let _ = shutdown_tx.send(true);
    }

    #[tokio::test]
    async fn corrupted_sha256_fails_verification() {
        let (addr, host_id, phone_id, manager, download_dir, shutdown_tx, _dir) =
            setup_data_harness().await;

        let payload = b"corrupted payload".to_vec();
        let ack = manager
            .handle_file_offer(FileOffer {
                transfer_id: "tx-bad-sha".into(),
                total_bytes: payload.len() as u64,
                files: vec![FileEntry {
                    file_id: "bad".into(),
                    relative_path: "corrupt.txt".into(),
                    size_bytes: payload.len() as u64,
                    sha256: "0000000000000000000000000000000000000000000000000000000000000000".into(),
                    modified_ms: 0,
                }],
            })
            .await
            .unwrap();
        assert!(ack.accepted);

        let complete = send_bytes_to_data_server(
            addr,
            &phone_id,
            host_id.fingerprint_sha256.clone(),
            DataStreamHeader {
                transfer_id: "tx-bad-sha".into(),
                file_id: "bad".into(),
                offset: 0,
                length: payload.len() as u64,
            },
            &payload,
            true,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!complete.verified_ok);
        assert!(!download_dir.join("corrupt.txt").exists());
        let _ = shutdown_tx.send(true);
    }
}
