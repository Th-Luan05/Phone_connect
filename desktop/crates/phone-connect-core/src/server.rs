use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use rustls_pki_types::ServerName;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tokio_rustls::{client::TlsStream as ClientTlsStream, TlsAcceptor, TlsConnector};
use tracing::{debug, info, warn};

use crate::config::now_ms;
use crate::error::{CoreError, CoreResult};
use crate::framing::{read_frame, write_frame};
use crate::pairing::PairingManager;
use crate::proto::{envelope, Envelope, ErrorMessage, Hello, Platform, Pong};
use crate::security::{
    cert_fingerprint_sha256, derive_sas_pin, export_sas_material_client,
    export_sas_material_server, DeviceIdentity,
};
use crate::PROTOCOL_VERSION;

/// Metadata for an active TLS 1.3 Control Channel connection.
#[derive(Debug, Clone)]
pub struct PeerSessionInfo {
    pub peer_addr: SocketAddr,
    pub cert_fingerprint_sha256: String,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub is_trusted: bool,
}

/// Extension point for feature modules (Mouse, Presentation, Media, Clipboard, File, Command, VFS).
#[async_trait]
pub trait ControlHandler: Send + Sync {
    async fn handle_envelope(
        &self,
        session: &PeerSessionInfo,
        envelope: Envelope,
    ) -> CoreResult<Option<Envelope>>;

    async fn on_session_connected(&self, _session: &PeerSessionInfo) {}

    async fn on_session_disconnected(&self, _session: &PeerSessionInfo) {}
}

/// Default handler used before feature modules are attached.
#[derive(Debug, Default)]
pub struct NoopControlHandler;

#[async_trait]
impl ControlHandler for NoopControlHandler {
    async fn handle_envelope(
        &self,
        _session: &PeerSessionInfo,
        _envelope: Envelope,
    ) -> CoreResult<Option<Envelope>> {
        Ok(None)
    }
}

/// TLS 1.3 (`TCP_NODELAY`) Control Channel server handling authentication,
/// pairing, keepalive, and dispatching feature envelopes.
pub struct ControlServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    acceptor: TlsAcceptor,
    pairing: Arc<PairingManager>,
    handler: Arc<dyn ControlHandler>,
    outbound_tx: broadcast::Sender<Envelope>,
}

impl ControlServer {
    pub async fn bind(
        bind_addr: SocketAddr,
        pairing: Arc<PairingManager>,
        handler: Arc<dyn ControlHandler>,
    ) -> CoreResult<Self> {
        let server_cfg = pairing.identity().build_server_config()?;
        let acceptor = TlsAcceptor::from(server_cfg);
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        let (outbound_tx, _) = broadcast::channel(128);

        info!(addr = %local_addr, "ControlServer listening (TLS 1.3, TCP_NODELAY)");

        Ok(Self {
            listener,
            local_addr,
            acceptor,
            pairing,
            handler,
            outbound_tx,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns a broadcast sender to push unsolicited `Envelope`s (e.g. PC -> Android
    /// clipboard updates or media updates) to all connected & trusted sessions.
    pub fn outbound_sender(&self) -> broadcast::Sender<Envelope> {
        self.outbound_tx.clone()
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> CoreResult<()> {
        let next_reply_id = Arc::new(AtomicU64::new(1));

        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        info!("ControlServer shutting down");
                        break;
                    }
                }
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, peer_addr)) => {
                            let acceptor = self.acceptor.clone();
                            let pairing = Arc::clone(&self.pairing);
                            let handler = Arc::clone(&self.handler);
                            let reply_ids = Arc::clone(&next_reply_id);
                            let outbound_rx = self.outbound_tx.subscribe();

                            tokio::spawn(async move {
                                if let Err(e) = handle_connection(
                                    stream,
                                    peer_addr,
                                    acceptor,
                                    pairing,
                                    handler,
                                    reply_ids,
                                    outbound_rx,
                                ).await {
                                    warn!(peer = %peer_addr, error = %e, "Control connection closed with error");
                                }
                            });
                        }
                        Err(e) => {
                            warn!(error = %e, "TCP accept error");
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

async fn handle_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    acceptor: TlsAcceptor,
    pairing: Arc<PairingManager>,
    handler: Arc<dyn ControlHandler>,
    reply_ids: Arc<AtomicU64>,
    mut outbound_rx: broadcast::Receiver<Envelope>,
) -> CoreResult<()> {
    stream.set_nodelay(true)?;
    let mut tls_stream = acceptor
        .accept(stream)
        .await
        .map_err(|e| CoreError::Tls(format!("TLS handshake failed: {e}")))?;

    let (peer_cert_fp, sas_secret) = {
        let (_, conn) = tls_stream.get_ref();
        let peer_cert = conn
            .peer_certificates()
            .and_then(|certs| certs.first())
            .ok_or_else(|| CoreError::Unauthorized("Peer presented no TLS certificate".into()))?;
        let fp = cert_fingerprint_sha256(peer_cert.as_ref());
        let secret = export_sas_material_server(conn)?;
        (fp, secret)
    };

    let trusted_entry = pairing
        .config()
        .read()
        .await
        .find_trusted_by_fingerprint(&peer_cert_fp)
        .cloned();

    let mut session = PeerSessionInfo {
        peer_addr,
        cert_fingerprint_sha256: peer_cert_fp.clone(),
        device_id: trusted_entry.as_ref().map(|d| d.device_id.clone()),
        device_name: trusted_entry.as_ref().map(|d| d.device_name.clone()),
        is_trusted: trusted_entry.is_some(),
    };

    debug!(
        peer = %peer_addr,
        fp = %session.cert_fingerprint_sha256,
        trusted = session.is_trusted,
        "Control TLS session established"
    );

    let mut announced_connected = false;
    if session.is_trusted {
        pairing
            .record_last_known_ip(&session.cert_fingerprint_sha256, peer_addr.ip())
            .await;
        handler.on_session_connected(&session).await;
        announced_connected = true;
    }

    let loop_result: CoreResult<()> = async {
        loop {
            let env: Envelope = tokio::select! {
                pushed = outbound_rx.recv() => {
                    match pushed {
                        Ok(msg) if session.is_trusted => {
                            write_frame(&mut tls_stream, &msg).await?;
                            continue;
                        }
                        Ok(_) => continue,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
                frame = read_frame(&mut tls_stream) => {
                    match frame {
                        Ok(env) => env,
                        Err(CoreError::Io(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                            return Ok(());
                        }
                        Err(e) => return Err(e),
                    }
                }
            };

            let incoming_id = env.id;
            match env.payload {
                Some(envelope::Payload::Hello(hello)) => {
                    if !hello.device_id.is_empty() {
                        session.device_id = Some(hello.device_id);
                    }
                    if !hello.device_name.is_empty() {
                        session.device_name = Some(hello.device_name);
                    }

                    let cfg = pairing.config().read().await;
                    let host_hello = Hello {
                        device_id: cfg.device_id.clone(),
                        device_name: cfg.device_name.clone(),
                        platform: current_proto_platform() as i32,
                        protocol_version: PROTOCOL_VERSION,
                        data_port: cfg.data_port as u32,
                    };
                    drop(cfg);

                    let reply = Envelope {
                        id: reply_ids.fetch_add(1, Ordering::Relaxed),
                        timestamp_ms: now_ms(),
                        payload: Some(envelope::Payload::Hello(host_hello)),
                    };
                    write_frame(&mut tls_stream, &reply).await?;
                }
                Some(envelope::Payload::PairRequest(req)) => {
                    let req_dev_id = req.device_id.clone();
                    let req_dev_name = req.device_name.clone();
                    let resp = pairing
                        .handle_pair_request(req, &session.cert_fingerprint_sha256, &sas_secret)
                        .await?;

                    if resp.accepted {
                        session.is_trusted = true;
                        session.device_id = Some(req_dev_id);
                        session.device_name = Some(req_dev_name);
                        pairing
                            .record_last_known_ip(&session.cert_fingerprint_sha256, peer_addr.ip())
                            .await;
                        if !announced_connected {
                            handler.on_session_connected(&session).await;
                            announced_connected = true;
                        }
                    }

                    let reply = Envelope {
                        id: reply_ids.fetch_add(1, Ordering::Relaxed),
                        timestamp_ms: now_ms(),
                        payload: Some(envelope::Payload::PairResponse(resp)),
                    };
                    write_frame(&mut tls_stream, &reply).await?;
                }
                Some(payload) => {
                    if !session.is_trusted {
                        let err_reply = Envelope {
                            id: reply_ids.fetch_add(1, Ordering::Relaxed),
                            timestamp_ms: now_ms(),
                            payload: Some(envelope::Payload::Error(ErrorMessage {
                                code: 401,
                                message: "Unauthorized: device is not paired".into(),
                                ref_envelope_id: incoming_id,
                            })),
                        };
                        write_frame(&mut tls_stream, &err_reply).await?;
                        continue;
                    }

                    match payload {
                        envelope::Payload::Ping(ping) => {
                            let reply = Envelope {
                                id: reply_ids.fetch_add(1, Ordering::Relaxed),
                                timestamp_ms: now_ms(),
                                payload: Some(envelope::Payload::Pong(Pong { seq: ping.seq })),
                            };
                            write_frame(&mut tls_stream, &reply).await?;
                        }
                        other => {
                            let full_env = Envelope {
                                id: incoming_id,
                                timestamp_ms: env.timestamp_ms,
                                payload: Some(other),
                            };
                            if let Some(reply) = handler.handle_envelope(&session, full_env).await? {
                                write_frame(&mut tls_stream, &reply).await?;
                            }
                        }
                    }
                }
                None => {}
            }
        }
    }
    .await;

    if announced_connected {
        handler.on_session_disconnected(&session).await;
    }

    loop_result
}

/// TLS 1.3 (`TCP_NODELAY`) Control Channel client (used by tests & desktop/CLI clients).
pub struct ControlClient {
    stream: ClientTlsStream<TcpStream>,
    local_fingerprint: String,
    server_fingerprint: String,
    sas_secret: [u8; 32],
    next_id: u64,
}

impl ControlClient {
    pub async fn connect(
        addr: SocketAddr,
        identity: &DeviceIdentity,
        expected_server_fingerprint: Option<String>,
    ) -> CoreResult<Self> {
        let client_cfg = identity.build_client_config(expected_server_fingerprint)?;
        let connector = TlsConnector::from(client_cfg);

        let tcp = TcpStream::connect(addr).await?;
        tcp.set_nodelay(true)?;

        let server_name = ServerName::try_from("localhost")
            .map_err(|e| CoreError::Tls(format!("invalid server name: {e}")))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| CoreError::Tls(format!("TLS client connect failed: {e}")))?;

        let (server_fingerprint, sas_secret) = {
            let (_, conn) = tls.get_ref();
            let cert = conn
                .peer_certificates()
                .and_then(|c| c.first())
                .ok_or_else(|| CoreError::Tls("Server presented no certificate".into()))?;
            let fp = cert_fingerprint_sha256(cert.as_ref());
            let secret = export_sas_material_client(conn)?;
            (fp, secret)
        };

        Ok(Self {
            stream: tls,
            local_fingerprint: identity.fingerprint_sha256.clone(),
            server_fingerprint,
            sas_secret,
            next_id: 1,
        })
    }

    pub fn server_fingerprint(&self) -> &str {
        &self.server_fingerprint
    }

    /// Computes the 6-digit SAS PIN bound to this TLS 1.3 session.
    pub fn compute_sas_pin(&self) -> String {
        derive_sas_pin(&self.sas_secret, &self.local_fingerprint, &self.server_fingerprint)
    }

    pub async fn send_payload(&mut self, payload: envelope::Payload) -> CoreResult<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let env = Envelope {
            id,
            timestamp_ms: now_ms(),
            payload: Some(payload),
        };
        write_frame(&mut self.stream, &env).await?;
        Ok(id)
    }

    pub async fn recv(&mut self) -> CoreResult<Envelope> {
        read_frame(&mut self.stream).await
    }

    pub async fn request(&mut self, payload: envelope::Payload) -> CoreResult<Envelope> {
        self.send_payload(payload).await?;
        self.recv().await
    }
}

fn current_proto_platform() -> Platform {
    #[cfg(target_os = "windows")]
    {
        Platform::Windows
    }
    #[cfg(target_os = "linux")]
    {
        Platform::LinuxWayland
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        Platform::Unspecified
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    use tempfile::tempdir;
    use tokio::sync::{mpsc, RwLock};

    use crate::config::ConfigStore;
    use crate::pairing::{PendingPinApproval, DEFAULT_QR_TTL_SECS};
    use crate::proto::{PairRequest, PairingMethod, Ping};

    struct TestServerHarness {
        addr: SocketAddr,
        host_identity: DeviceIdentity,
        pairing: Arc<PairingManager>,
        store: ConfigStore,
        shutdown_tx: watch::Sender<bool>,
        _dir: tempfile::TempDir,
    }

    async fn spawn_test_server(pin_tx: Option<mpsc::Sender<PendingPinApproval>>) -> TestServerHarness {
        let dir = tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let mut cfg = store.load_or_create().unwrap();
        cfg.device_name = "Test Fedora Host".into();
        store.save(&cfg).unwrap();

        let host_identity =
            DeviceIdentity::load_or_generate(&store, &cfg.device_id, &cfg.device_name).unwrap();
        let pairing = Arc::new(
            PairingManager::new(
                Arc::new(RwLock::new(cfg)),
                store.clone(),
                host_identity.clone(),
                pin_tx,
            )
            .with_pin_timeout(Duration::from_secs(5)),
        );

        let server = ControlServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Arc::clone(&pairing),
            Arc::new(NoopControlHandler),
        )
        .await
        .unwrap();
        let addr = server.local_addr();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        tokio::spawn(async move {
            let _ = server.run(shutdown_rx).await;
        });

        TestServerHarness {
            addr,
            host_identity,
            pairing,
            store,
            shutdown_tx,
            _dir: dir,
        }
    }

    #[tokio::test]
    async fn qr_pairing_end_to_end_and_auth_gate() {
        let harness = spawn_test_server(None).await;
        let phone_id = DeviceIdentity::generate("android-pixel", "Pixel 6").unwrap();

        // 1. Start QR pairing on Desktop
        let qr = harness
            .pairing
            .start_qr_pairing(DEFAULT_QR_TTL_SECS, harness.addr.port())
            .await
            .unwrap();
        assert_eq!(qr.cert_fingerprint_sha256, harness.host_identity.fingerprint_sha256);

        // 2. Connect with pinned server fingerprint from QR
        let mut client = ControlClient::connect(
            harness.addr,
            &phone_id,
            Some(qr.cert_fingerprint_sha256.clone()),
        )
        .await
        .unwrap();

        // 3. Before pairing, Ping must be rejected with 401 Unauthorized
        let unauth_reply = client
            .request(envelope::Payload::Ping(Ping { seq: 1 }))
            .await
            .unwrap();
        match unauth_reply.payload {
            Some(envelope::Payload::Error(err)) => assert_eq!(err.code, 401),
            other => panic!("Expected 401 error before pairing, got {other:?}"),
        }

        // 4. Send QR PairRequest -> Accepted
        let pair_reply = client
            .request(envelope::Payload::PairRequest(PairRequest {
                device_id: "android-pixel".into(),
                device_name: "Pixel 6".into(),
                platform: Platform::Android as i32,
                method: PairingMethod::QrToken as i32,
                pairing_token: qr.pairing_token.clone(),
                cert_fingerprint_sha256: phone_id.fingerprint_sha256.clone(),
            }))
            .await
            .unwrap();
        match pair_reply.payload {
            Some(envelope::Payload::PairResponse(resp)) => {
                assert!(resp.accepted, "QR pair failed: {}", resp.reason);
                assert_eq!(resp.host_device_name, "Test Fedora Host");
            }
            other => panic!("Expected PairResponse, got {other:?}"),
        }

        // 5. Same session is now authenticated -> Ping/Pong succeeds
        let pong = client
            .request(envelope::Payload::Ping(Ping { seq: 77 }))
            .await
            .unwrap();
        match pong.payload {
            Some(envelope::Payload::Pong(p)) => assert_eq!(p.seq, 77),
            other => panic!("Expected Pong, got {other:?}"),
        }

        // 6. Verify persisted on disk and reconnect works immediately without re-pairing
        let reloaded = harness.store.load_or_create().unwrap();
        assert!(reloaded.is_trusted_fingerprint(&phone_id.fingerprint_sha256));

        let mut client2 = ControlClient::connect(
            harness.addr,
            &phone_id,
            Some(harness.host_identity.fingerprint_sha256.clone()),
        )
        .await
        .unwrap();
        let pong2 = client2
            .request(envelope::Payload::Ping(Ping { seq: 99 }))
            .await
            .unwrap();
        match pong2.payload {
            Some(envelope::Payload::Pong(p)) => assert_eq!(p.seq, 99),
            other => panic!("Expected Pong on reconnect, got {other:?}"),
        }

        let _ = harness.shutdown_tx.send(true);
    }

    #[tokio::test]
    async fn qr_token_is_single_use_and_rejects_wrong_token() {
        let harness = spawn_test_server(None).await;
        let phone1 = DeviceIdentity::generate("phone-1", "Phone 1").unwrap();
        let phone2 = DeviceIdentity::generate("phone-2", "Phone 2").unwrap();

        let qr = harness
            .pairing
            .start_qr_pairing(DEFAULT_QR_TTL_SECS, harness.addr.port())
            .await
            .unwrap();

        // Wrong token must fail
        let mut c1 = ControlClient::connect(
            harness.addr,
            &phone1,
            Some(qr.cert_fingerprint_sha256.clone()),
        )
        .await
        .unwrap();
        let bad = c1
            .request(envelope::Payload::PairRequest(PairRequest {
                device_id: "phone-1".into(),
                device_name: "Phone 1".into(),
                platform: Platform::Android as i32,
                method: PairingMethod::QrToken as i32,
                pairing_token: "wrong-token".into(),
                cert_fingerprint_sha256: phone1.fingerprint_sha256.clone(),
            }))
            .await
            .unwrap();
        match bad.payload {
            Some(envelope::Payload::PairResponse(r)) => assert!(!r.accepted),
            other => panic!("Expected PairResponse, got {other:?}"),
        }

        // Correct token succeeds once
        let ok = c1
            .request(envelope::Payload::PairRequest(PairRequest {
                device_id: "phone-1".into(),
                device_name: "Phone 1".into(),
                platform: Platform::Android as i32,
                method: PairingMethod::QrToken as i32,
                pairing_token: qr.pairing_token.clone(),
                cert_fingerprint_sha256: phone1.fingerprint_sha256.clone(),
            }))
            .await
            .unwrap();
        match ok.payload {
            Some(envelope::Payload::PairResponse(r)) => assert!(r.accepted),
            other => panic!("Expected PairResponse, got {other:?}"),
        }

        // Replaying the same QR token from another phone must fail (single-use)
        let mut c2 = ControlClient::connect(
            harness.addr,
            &phone2,
            Some(qr.cert_fingerprint_sha256.clone()),
        )
        .await
        .unwrap();
        let replay = c2
            .request(envelope::Payload::PairRequest(PairRequest {
                device_id: "phone-2".into(),
                device_name: "Phone 2".into(),
                platform: Platform::Android as i32,
                method: PairingMethod::QrToken as i32,
                pairing_token: qr.pairing_token,
                cert_fingerprint_sha256: phone2.fingerprint_sha256.clone(),
            }))
            .await
            .unwrap();
        match replay.payload {
            Some(envelope::Payload::PairResponse(r)) => assert!(!r.accepted),
            other => panic!("Expected PairResponse, got {other:?}"),
        }

        let _ = harness.shutdown_tx.send(true);
    }

    #[tokio::test]
    async fn pin_sas_pairing_computes_matching_6_digit_pin_on_both_sides() {
        let (pin_tx, mut pin_rx) = mpsc::channel(4);
        let harness = spawn_test_server(Some(pin_tx)).await;
        let phone = DeviceIdentity::generate("android-pin", "Galaxy S22").unwrap();

        // Connect in TOFU mode (no pre-shared QR fingerprint)
        let mut client = ControlClient::connect(harness.addr, &phone, None)
            .await
            .unwrap();
        let client_sas_pin = client.compute_sas_pin();
        assert_eq!(client_sas_pin.len(), 6);

        // Simulate user on Desktop verifying the 6-digit PIN matches and clicking Approve
        let expected_pin = client_sas_pin.clone();
        let approver = tokio::spawn(async move {
            let pending = pin_rx.recv().await.unwrap();
            assert_eq!(pending.device_id, "android-pin");
            assert_eq!(pending.sas_pin, expected_pin);
            let _ = pending.responder.send(true);
        });

        let reply = client
            .request(envelope::Payload::PairRequest(PairRequest {
                device_id: "android-pin".into(),
                device_name: "Galaxy S22".into(),
                platform: Platform::Android as i32,
                method: PairingMethod::PinSas as i32,
                pairing_token: String::new(),
                cert_fingerprint_sha256: phone.fingerprint_sha256.clone(),
            }))
            .await
            .unwrap();

        approver.await.unwrap();
        match reply.payload {
            Some(envelope::Payload::PairResponse(r)) => {
                assert!(r.accepted);
                assert_eq!(r.sas_pin, client_sas_pin);
            }
            other => panic!("Expected PairResponse, got {other:?}"),
        }

        // Now Ping succeeds
        let pong = client
            .request(envelope::Payload::Ping(Ping { seq: 5 }))
            .await
            .unwrap();
        match pong.payload {
            Some(envelope::Payload::Pong(p)) => assert_eq!(p.seq, 5),
            other => panic!("Expected Pong, got {other:?}"),
        }

        let _ = harness.shutdown_tx.send(true);
    }

    #[tokio::test]
    async fn server_fingerprint_pinning_rejects_mismatch() {
        let harness = spawn_test_server(None).await;
        let phone = DeviceIdentity::generate("android-pinned", "Phone").unwrap();

        let result = ControlClient::connect(
            harness.addr,
            &phone,
            Some("0000000000000000000000000000000000000000000000000000000000000000".into()),
        )
        .await;

        assert!(result.is_err(), "Expected TLS pinning error on wrong fingerprint");
        let _ = harness.shutdown_tx.send(true);
    }
}
